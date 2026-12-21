//! A bounded spool for observation requests. A sender owns one spool directory.

use crate::{Accepted, Ingest, MAX_BODY_BYTES, MAX_RECORDS, VERSION};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const DEFAULT_LIMIT_BYTES: u64 = 256 * 1024 * 1024;

pub struct Spool {
    directory: PathBuf,
    // Keep the advisory lock for the lifetime of the spool.
    _owner: File,
    limit: u64,
}

pub struct Pending {
    path: PathBuf,
    request: Ingest,
}

impl Pending {
    pub fn request(&self) -> &Ingest {
        &self.request
    }
}

pub struct EvictedSamples {
    pub records: usize,
    pub from_ms: u64,
    pub to_ms: u64,
}

pub struct PendingGroup {
    paths: Vec<PathBuf>,
    request: Ingest,
}

impl PendingGroup {
    pub fn request(&self) -> &Ingest {
        &self.request
    }
}

#[derive(Debug)]
pub enum EnqueueError {
    Full,
    TooLarge,
    Invalid,
    Io(io::Error),
}

impl From<io::Error> for EnqueueError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Spool {
    pub fn open(directory: &Path, limit: u64) -> io::Result<Self> {
        let directory = directory.canonicalize()?;
        let owner = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join("owner.lock"))?;
        owner.try_lock().map_err(io::Error::from)?;
        let temporary = directory.join("pending.tmp");
        if temporary.exists() {
            fs::remove_file(temporary)?;
        }
        Ok(Self {
            directory,
            _owner: owner,
            limit,
        })
    }

    fn files(&self) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "batch")
                && entry.file_type()?.is_file()
            {
                files.push(entry.path());
            }
        }
        files.sort_unstable();
        Ok(files)
    }

    pub fn enqueue(&mut self, request: &Ingest) -> Result<(), EnqueueError> {
        self.enqueue_with_policy(request, false).map(|_| ())
    }

    pub fn enqueue_recent(
        &mut self,
        request: &Ingest,
    ) -> Result<Option<EvictedSamples>, EnqueueError> {
        self.enqueue_with_policy(request, true)
    }

    fn enqueue_with_policy(
        &mut self,
        request: &Ingest,
        evict_oldest: bool,
    ) -> Result<Option<EvictedSamples>, EnqueueError> {
        let first = request.batches.first().ok_or(EnqueueError::Invalid)?;
        let bytes = serde_json::to_vec(request).map_err(|_| EnqueueError::Invalid)?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err(EnqueueError::TooLarge);
        }
        if bytes.len() as u64 > self.limit {
            return Err(EnqueueError::Full);
        }
        let files = self
            .files()?
            .into_iter()
            .map(|path| {
                let size = fs::metadata(&path)?.len();
                Ok::<_, io::Error>((path, size))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let used = files
            .iter()
            .fold(0_u64, |total, (_, size)| total.saturating_add(*size));
        let mut excess = used
            .saturating_add(bytes.len() as u64)
            .saturating_sub(self.limit);
        if excess > 0 && !evict_oldest {
            return Err(EnqueueError::Full);
        }
        let mut obsolete = Vec::new();
        let mut evicted = EvictedSamples {
            records: 0,
            from_ms: u64::MAX,
            to_ms: 0,
        };
        for (path, size) in files {
            if excess == 0 {
                break;
            }
            let pending = Self::load(path)?;
            for batch in pending.request.batches {
                for sample in batch.records {
                    evicted.records += 1;
                    evicted.from_ms = evicted.from_ms.min(sample.sampled_at_ms);
                    evicted.to_ms = evicted.to_ms.max(sample.sampled_at_ms);
                }
            }
            excess = excess.saturating_sub(size);
            obsolete.push(pending.path);
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| EnqueueError::Invalid)?
            .as_nanos();
        let destination = self
            .directory
            .join(format!("{timestamp:039}-{}.batch", first.batch_id));
        self.persist(&bytes, &destination, false)?;
        if !obsolete.is_empty() {
            self.discard_paths(obsolete)?;
        }
        Ok((evicted.records > 0).then_some(evicted))
    }

    fn persist(&self, bytes: &[u8], destination: &Path, replace: bool) -> io::Result<()> {
        let temporary = self.directory.join("pending.tmp");
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let outcome = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            if replace {
                fs::rename(&temporary, destination)?;
            } else {
                fs::hard_link(&temporary, destination)?;
                fs::remove_file(&temporary)?;
            }
            File::open(&self.directory)?.sync_all()
        })();
        if outcome.is_err() {
            let _ = fs::remove_file(temporary);
        }
        outcome
    }

    pub fn oldest(&self) -> io::Result<Option<Pending>> {
        self.files()?.into_iter().next().map(Self::load).transpose()
    }

    /// Group a bounded prefix of the disk queue without changing its batch IDs.
    pub fn oldest_group(&self) -> io::Result<Option<PendingGroup>> {
        let mut paths = Vec::new();
        let mut batches = Vec::new();
        let mut bytes = 0;
        let mut records = 0;
        for path in self.files()?.into_iter().take(64) {
            let size = fs::metadata(&path)?.len();
            if !paths.is_empty() && bytes + size > MAX_BODY_BYTES as u64 {
                break;
            }
            let pending = Self::load(path)?;
            let count = pending
                .request
                .batches
                .iter()
                .map(|batch| batch.records.len())
                .sum::<usize>();
            if !paths.is_empty() && records + count > MAX_RECORDS {
                break;
            }
            bytes += size;
            records += count;
            paths.push(pending.path);
            batches.extend(pending.request.batches);
        }
        Ok((!paths.is_empty()).then_some(PendingGroup {
            paths,
            request: Ingest {
                version: VERSION,
                batches,
            },
        }))
    }

    /// Retire completed files together after delivery has resolved every batch.
    pub fn discard_group(&mut self, group: PendingGroup) -> io::Result<()> {
        self.discard_paths(group.paths)
    }

    fn load(path: PathBuf) -> io::Result<Pending> {
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(MAX_BODY_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversize spool record",
            ));
        }
        let request = serde_json::from_slice(&bytes)?;
        Ok(Pending { path, request })
    }

    /// Atomically remove revoked batches from each queued request while
    /// preserving the unchanged batches and their event IDs.
    pub fn retain(&mut self, mut allowed: impl FnMut(&crate::Batch) -> bool) -> io::Result<usize> {
        let mut removed = 0;
        for path in self.files()? {
            let mut pending = Self::load(path)?;
            let previous = pending.request.batches.len();
            pending.request.batches.retain(&mut allowed);
            removed += previous - pending.request.batches.len();
            if pending.request.batches.is_empty() {
                self.discard(pending)?;
            } else if pending.request.batches.len() != previous {
                let revised = serde_json::to_vec(&pending.request)?;
                self.persist(&revised, &pending.path, true)?;
            }
        }
        Ok(removed)
    }

    /// Remove a request whose observations are no longer eligible to send.
    pub fn discard(&mut self, pending: Pending) -> io::Result<()> {
        self.discard_paths([pending.path])
    }

    fn discard_paths(&self, paths: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
        for path in paths {
            if path.parent() != Some(self.directory.as_path()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "spool owner mismatch",
                ));
            }
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        File::open(&self.directory)?.sync_all()
    }

    pub fn confirm(&mut self, pending: Pending, accepted: &Accepted) -> io::Result<bool> {
        if pending.path.parent() != Some(self.directory.as_path())
            || !accepted.confirms(&pending.request)
        {
            return Ok(false);
        }
        self.discard(pending)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Batch, Counters, Kind, Sample, VERSION};
    use uuid::Uuid;

    #[test]
    fn resumes_with_same_ids_and_requires_exact_confirmation() {
        let directory = tempfile::tempdir().unwrap();
        let spool = Spool::open(directory.path(), 1024).unwrap();
        assert!(Spool::open(directory.path(), 1024).is_err());
        let batch_id = Uuid::from_u128(1);
        let request = Ingest {
            version: VERSION,
            batches: vec![Batch {
                batch_id,
                source_id: "node".into(),
                resource_id: Uuid::from_u128(2),
                generation: 1,
                kind: Kind::InstanceMetrics,
                records: vec![Sample {
                    event_id: Uuid::from_u128(3),
                    sampled_at_ms: 20,
                    counters: Counters::default(),
                }],
            }],
        };
        let mut mixed = request.clone();
        let mut revoked = mixed.batches[0].clone();
        revoked.batch_id = Uuid::from_u128(4);
        revoked.records[0].event_id = Uuid::from_u128(5);
        mixed.batches.push(revoked);
        // Use a larger quota to exercise revocation and then resume with the original limit.
        drop(spool);
        let mut spool = Spool::open(directory.path(), 2048).unwrap();
        spool.enqueue(&mixed).unwrap();
        assert_eq!(spool.retain(|batch| batch.batch_id == batch_id).unwrap(), 1);
        drop(spool);
        let mut spool = Spool::open(directory.path(), 1024).unwrap();
        assert!(matches!(spool.enqueue(&request), Err(EnqueueError::Full)));
        let pending = spool.oldest().unwrap().unwrap();
        assert_eq!(
            pending.request.batches[0].records,
            request.batches[0].records
        );
        assert!(
            !spool
                .confirm(
                    pending,
                    &Accepted {
                        accepted: vec![batch_id, batch_id]
                    }
                )
                .unwrap()
        );
        let pending = spool.oldest().unwrap().unwrap();
        assert!(
            spool
                .confirm(
                    pending,
                    &Accepted {
                        accepted: vec![batch_id]
                    }
                )
                .unwrap()
        );
        assert!(spool.oldest().unwrap().is_none());
    }

    #[test]
    fn groups_spooled_records_without_changing_event_ids() {
        let directory = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(directory.path(), DEFAULT_LIMIT_BYTES).unwrap();
        let batches: Vec<_> = (1..=3)
            .map(|id| Batch {
                batch_id: Uuid::from_u128(id),
                source_id: "node".into(),
                resource_id: Uuid::from_u128(10),
                generation: 1,
                kind: Kind::InstanceMetrics,
                records: vec![Sample {
                    event_id: Uuid::from_u128(id + 20),
                    sampled_at_ms: id as u64,
                    counters: Counters::default(),
                }],
            })
            .collect();
        for batch in &batches {
            spool
                .enqueue(&Ingest {
                    version: VERSION,
                    batches: vec![batch.clone()],
                })
                .unwrap();
        }
        let group = spool.oldest_group().unwrap().unwrap();
        for (expected, actual) in batches.iter().zip(&group.request().batches) {
            assert_eq!(actual.batch_id, expected.batch_id);
            assert_eq!(actual.records, expected.records);
        }
        assert_eq!(group.request().batches.len(), batches.len());
        spool.discard_group(group).unwrap();
        assert!(spool.oldest_group().unwrap().is_none());
    }

    #[test]
    fn at_capacity_recent_enqueue_preserves_newest_records() {
        let directory = tempfile::tempdir().unwrap();
        let request = |id| Ingest {
            version: VERSION,
            batches: vec![Batch {
                batch_id: Uuid::from_u128(id),
                source_id: "node".into(),
                resource_id: Uuid::from_u128(10),
                generation: 1,
                kind: Kind::InstanceMetrics,
                records: vec![Sample {
                    event_id: Uuid::from_u128(id + 20),
                    sampled_at_ms: id as u64,
                    counters: Counters::default(),
                }],
            }],
        };
        let first = request(1);
        let latest = request(2);
        let limit = serde_json::to_vec(&latest).unwrap().len() as u64;
        let mut spool = Spool::open(directory.path(), limit).unwrap();
        assert!(spool.enqueue_recent(&first).unwrap().is_none());
        let loss = spool.enqueue_recent(&latest).unwrap().unwrap();
        assert_eq!((loss.records, loss.from_ms, loss.to_ms), (1, 1, 1));
        drop(spool);
        let spool = Spool::open(directory.path(), limit).unwrap();
        let pending = spool.oldest_group().unwrap().unwrap();
        assert_eq!(
            pending.request().batches[0].records,
            latest.batches[0].records
        );
    }
}
