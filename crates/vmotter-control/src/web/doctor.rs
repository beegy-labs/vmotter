use super::{Config, FilePath, Result, Worker, load_startup, runtime, worker_command};
use anyhow::{Context, ensure};
use std::sync::Arc;
use tokio::task::JoinSet;
use vmotter_worker::Capacity;

async fn check_worker(config: &Config, worker: &Worker) -> Result<(Capacity, u64)> {
    let percent = worker.cpu_allocation_percent.to_string();
    // Keep remote stderr and secrets out of the installation report.
    let bytes = worker_command(
        config,
        worker,
        &["capacity", "--cpu-allocation-percent", &percent],
        12,
    )
    .await
    .map_err(|_| anyhow::anyhow!("check SSH, host key, worker binary and libvirt permissions"))?;
    let capacity = serde_json::from_slice(&bytes)
        .context("check the worker's capacity response and version")?;
    let path = worker.storage.to_str().context("invalid storage path")?;
    let bytes = worker_command(config, worker, &["storage-free", "--storage", path], 12)
        .await
        .map_err(|_| anyhow::anyhow!("check the worker storage path and storage-free command"))?;
    let free: u64 = serde_json::from_slice(&bytes).context("invalid storage capacity response")?;
    ensure!(free > 0, "worker storage is full");
    Ok((capacity, free))
}

pub fn doctor(config: &FilePath, dashboard: &FilePath) -> Result<()> {
    let startup = load_startup(config, dashboard)?;
    let config = Arc::new(startup.config);
    println!("OK   Controller configuration and dashboard entry point");
    let db_ok = crate::storage::connect()
        .and_then(|mut db| {
            db.simple_query("SELECT 1")?;
            Ok(())
        })
        .is_ok();
    if db_ok {
        println!("OK   PostgreSQL connection");
    } else {
        eprintln!("FAIL PostgreSQL: check VMOTTER_DATABASE_URL, local socket and database role");
    }
    let workers_ok = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut tasks = JoinSet::new();
            let mut names = config.workers.keys();
            let mut ok = true;
            loop {
                while tasks.len() < 8 {
                    let Some(name) = names.next().cloned() else {
                        break;
                    };
                    let config = config.clone();
                    tasks.spawn(async move {
                        let result = check_worker(&config, &config.workers[&name]).await;
                        (name, result)
                    });
                }
                let Some(result) = tasks.join_next().await else {
                    break;
                };
                let (name, check) = result?;
                match check {
                    Ok((capacity, free)) => println!(
                        "OK   {name:?}: {} logical CPUs, {} MiB RAM available, {} MiB filesystem free",
                        capacity.total_vcpus,
                        capacity.available_memory_mib,
                        free >> 20
                    ),
                    Err(error) => {
                        ok = false;
                        eprintln!("FAIL {name:?}: {error}");
                    }
                }
            }
            Ok::<_, anyhow::Error>(ok)
        })?;
    ensure!(db_ok && workers_ok, "some prerequisites failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_example_needs_no_optional_services() {
        let example: Config =
            serde_json::from_str(include_str!("../../../../examples/controller.minimal.json"))
                .unwrap();
        assert_eq!(example.workers.len(), 1);
        assert!(
            example.worker_cluster.is_none()
                && example.dns.is_none()
                && example.instance_history.is_none()
                && example.monitoring.is_none()
        );
    }
}
