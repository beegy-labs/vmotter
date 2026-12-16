use anyhow::Result;
use postgres::Client;
use serde_json::Value;
use std::time::Duration;
use tokio::task::spawn_blocking;

const LOCK_DOMAIN: i64 = 197011036;

#[derive(Debug)]
pub(super) struct Snapshot {
    pub kind: String,
    pub source: String,
    pub revision: u64,
    pub observed_at: Option<u64>,
    pub failed_at: Option<u64>,
    pub sample: Option<Value>,
}

pub(super) struct Lease {
    client: Option<Client>,
    kind: &'static str,
    source: String,
}

pub(super) enum Collection {
    Local,
    Shared(Lease),
    Skip,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            // postgres::Client closes its internal runtime when dropped.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(move || drop(client));
            } else {
                drop(client);
            }
        }
    }
}

impl Collection {
    pub(super) async fn begin(
        shared: bool,
        kind: &'static str,
        source: &str,
        interval: Duration,
    ) -> Result<Self> {
        if !shared {
            return Ok(Self::Local);
        }
        let source = source.to_owned();
        spawn_blocking(move || {
            let mut client = crate::storage::connect()?;
            let key = format!("{kind}/{source}");
            let acquired: bool = client
                .query_one(
                    "SELECT pg_try_advisory_lock(hashtextextended($1, $2))",
                    &[&key, &LOCK_DOMAIN],
                )?
                .get(0);
            if !acquired {
                return Ok(Self::Skip);
            }
            let recent = client
                .query_opt(
                    "SELECT last_attempt_at > clock_timestamp() - make_interval(secs => $3)
                 FROM vmotter.observation_snapshots WHERE kind=$1 AND source=$2",
                    &[&kind, &source, &interval.as_secs_f64()],
                )?
                .is_some_and(|row| row.get(0));
            if recent {
                return Ok(Self::Skip);
            }
            Ok(Self::Shared(Lease {
                client: Some(client),
                kind,
                source,
            }))
        })
        .await?
    }
}

impl Lease {
    pub(super) async fn finish<R: Send + 'static>(
        mut self,
        write: impl FnOnce(&mut Client, &'static str, &str) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let source = std::mem::take(&mut self.source);
        let kind = self.kind;
        let mut client = self.client.take().expect("owned database session");
        // The write must use the session holding the lock. A disconnected
        // collector cannot publish through a newly opened session.
        spawn_blocking(move || write(&mut client, kind, &source)).await?
    }

    pub(super) async fn publish(self, sample: Option<Value>) -> Result<()> {
        self.finish(move |client, kind, source| record(client, kind, source, sample))
            .await
    }
}

pub(super) fn record(
    client: &mut impl postgres::GenericClient,
    kind: &str,
    source: &str,
    sample: Option<Value>,
) -> Result<()> {
    client.execute(
        "INSERT INTO vmotter.observation_snapshots (kind,source,sample,observed_at,failed_at)
         VALUES ($1,$2,$3,CASE WHEN $3::jsonb IS NOT NULL THEN clock_timestamp() END,
             CASE WHEN $3 IS NULL THEN clock_timestamp() END)
         ON CONFLICT (kind,source) DO UPDATE SET
             revision=excluded.revision, last_attempt_at=excluded.last_attempt_at,
             sample=coalesce(excluded.sample,observation_snapshots.sample),
             observed_at=coalesce(excluded.observed_at,observation_snapshots.observed_at),
             failed_at=excluded.failed_at",
        &[&kind, &source, &sample],
    )?;
    Ok(())
}

pub(super) async fn updates(id_map: Value) -> Result<Vec<Snapshot>> {
    spawn_blocking(move || {
        let rows = crate::storage::connect()?.query(
            "SELECT s.kind,s.source,s.revision,s.sample,
                    floor(extract(epoch FROM s.observed_at))::bigint,
                    floor(extract(epoch FROM s.failed_at))::bigint
             FROM jsonb_to_recordset($1) AS requested(kind text,source text,revision bigint)
             JOIN vmotter.observation_snapshots s USING (kind,source)
             WHERE s.revision <> requested.revision",
            &[&id_map],
        )?;
        Ok(rows
            .into_iter()
            .map(|row| Snapshot {
                kind: row.get(0),
                source: row.get(1),
                revision: row.get::<_, i64>(2) as u64,
                sample: row.get(3),
                observed_at: row.get::<_, Option<i64>>(4).map(|value| value as u64),
                failed_at: row.get::<_, Option<i64>>(5).map(|value| value as u64),
            })
            .collect())
    })
    .await?
}

pub(super) async fn due(
    kind: &'static str,
    sources: Vec<String>,
    interval: Duration,
) -> Result<Vec<String>> {
    spawn_blocking(move || {
        Ok(crate::storage::connect()?.query(
            "SELECT configured.source FROM unnest($2::text[]) AS configured(source)
             LEFT JOIN vmotter.observation_snapshots seen ON seen.kind=$1 AND seen.source=configured.source
             WHERE seen.last_attempt_at IS NULL
                OR seen.last_attempt_at <= clock_timestamp() - make_interval(secs => $3)
             ORDER BY seen.last_attempt_at NULLS FIRST, configured.source",
            &[&kind, &sources, &interval.as_secs_f64()],
        )?.into_iter().map(|row| row.get(0)).collect())
    }).await?
}

pub(super) fn poll_interval(shared: bool, period: Duration) -> tokio::time::Interval {
    let poll = if shared { Duration::from_secs(5) } else { period };
    crate::clock::delayed_interval(poll)
}
