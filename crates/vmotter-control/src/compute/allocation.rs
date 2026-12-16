use crate::storage::connect;
use anyhow::Result;
use postgres::Client;
use std::collections::BTreeMap;

pub(crate) fn worker_cpu_allocations() -> Result<BTreeMap<String, u16>> {
    Ok(connect()?
        .query(
            "SELECT worker, percent FROM vmotter.worker_cpu_allocation",
            &[],
        )?
        .into_iter()
        .map(|row| (row.get(0), row.get::<_, i16>(1) as u16))
        .collect())
}

pub(crate) fn worker_cpu_allocation(client: &mut Client, worker: &str) -> Result<Option<u16>> {
    Ok(client
        .query_opt(
            "SELECT percent FROM vmotter.worker_cpu_allocation WHERE worker = $1",
            &[&worker],
        )?
        .map(|row| row.get::<_, i16>(0) as u16))
}

pub(crate) fn set_worker_cpu_allocation(worker: &str, percent: u16) -> Result<()> {
    connect()?.execute(
        "INSERT INTO vmotter.worker_cpu_allocation (worker, percent) VALUES ($1, $2)
         ON CONFLICT (worker) DO UPDATE SET percent = EXCLUDED.percent",
        &[&worker, &(percent as i16)],
    )?;
    Ok(())
}
