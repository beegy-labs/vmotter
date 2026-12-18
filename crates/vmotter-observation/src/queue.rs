//! A bounded spool for observation requests. A sender owns one spool directory.

use crate::{Accepted, Ingest, MAX_BODY_BYTES};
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
        let first = request.batches.first().ok_or(EnqueueError::Invalid)?;
        let bytes = serde_json::to_vec(request).map_err(|_| EnqueueError::Invalid)?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err(EnqueueError::TooLarge);
        }
        let used = self.files()?.into_iter().try_fold(0_u64, |total, path| {
            Ok::<_, io::Error>(total.saturating_add(fs::metadata(path)?.len()))
        })?;
        if used.saturating_add(bytes.len() as u64) > self.limit {
            return Err(EnqueueError::Full);
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| EnqueueError::Invalid)?
            .as_nanos();
        let destination = self
            .directory
            .join(format!("{timestamp:039}-{}.batch", first.batch_id));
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
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::hard_link(&temporary, destination)?;
            fs::remove_file(&temporary)?;
            File::open(&self.directory)?.sync_all()
        })();
        if outcome.is_err() {
            let _ = fs::remove_file(temporary);
        }
        outcome.map_err(Into::into)
    }

    pub fn oldest(&self) -> io::Result<Option<Pending>> {
        let Some(path) = self.files()?.into_iter().next() else {
            return Ok(None);
        };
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
        Ok(Some(Pending { path, request }))
    }

    pub fn confirm(&mut self, pending: Pending, accepted: &Accepted) -> io::Result<bool> {
        if pending.path.parent() != Some(self.directory.as_path())
            || !accepted.confirms(&pending.request)
        {
            return Ok(false);
        }
        fs::remove_file(pending.path)?;
        File::open(&self.directory)?.sync_all()?;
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
        let mut spool = Spool::open(directory.path(), 1024).unwrap();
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
        spool.enqueue(&request).unwrap();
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
}
