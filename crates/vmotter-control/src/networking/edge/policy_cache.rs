use super::{PolicyConfiguration, read_policy, read_route_configuration};
use anyhow::Result;
use postgres::fallible_iterator::FallibleIterator;
use std::{
    sync::{Arc, Once, RwLock},
    thread,
    time::{Duration, Instant},
};

const LISTEN: &str = "LISTEN vmotter_edge_policy_config_changed";
const CHECK_INTERVAL: Duration = Duration::from_secs(15);
const MAX_UNCHECKED: Duration = Duration::from_secs(20);
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

type CachedConfiguration = (Instant, Arc<PolicyConfiguration>);
static CONFIGURATION: RwLock<Option<CachedConfiguration>> = RwLock::new(None);
static START_LISTENER: Once = Once::new();

pub(crate) fn route_configuration(
    use_cache: bool,
    include_identities: bool,
) -> Result<Arc<PolicyConfiguration>> {
    if !use_cache {
        return read_current(include_identities);
    }
    START_LISTENER.call_once(|| {
        if let Err(error) = thread::Builder::new()
            .name("vmotter-edge-policy-cache".into())
            .spawn(|| loop {
                if let Err(error) = listen() {
                    *CONFIGURATION.write().unwrap() = None;
                    eprintln!("VMOtter Edge configuration listener: {error:#}");
                }
                thread::sleep(RECONNECT_DELAY);
            })
        {
            eprintln!("VMOtter Edge configuration listener could not start: {error}");
        }
    });
    if let Some((checked, snapshot)) = CONFIGURATION.read().unwrap().as_ref()
        && checked.elapsed() < MAX_UNCHECKED
    {
        return Ok(Arc::clone(snapshot));
    }
    // Requests keep working during initialization and reconnect. They never
    // extend the lifetime of a snapshot published by the listener.
    read_current(include_identities)
}

fn read_current(include_identities: bool) -> Result<Arc<PolicyConfiguration>> {
    let mut client = crate::storage::connect()?;
    let snapshot = if include_identities {
        read_route_configuration(&mut client)?
    } else {
        let (generation, desired) = read_policy(&mut client)?;
        PolicyConfiguration {
            generation,
            desired,
            identities: Default::default(),
        }
    };
    Ok(Arc::new(snapshot))
}

fn listen() -> Result<()> {
    let mut client = crate::storage::connect()?;
    // Start listening before the initial read so changes during it are queued.
    client.batch_execute("SET application_name = 'vmotter-edge-policy-cache'")?;
    client.batch_execute(LISTEN)?;
    let mut snapshot = Arc::new(read_route_configuration(&mut client)?);
    loop {
        *CONFIGURATION.write().unwrap() = Some((Instant::now(), Arc::clone(&snapshot)));
        let changed = client.notifications().timeout_iter(CHECK_INTERVAL).next()?.is_some();
        if !changed {
            // Keep a single low-rate liveness check for all Edge pollers.
            let generation: i64 = client
                .query_one("SELECT generation FROM vmotter.edge_policy WHERE id", &[])?
                .get(0);
            if generation == snapshot.generation && client.notifications().iter().next()?.is_none() {
                continue;
            }
        }
        *CONFIGURATION.write().unwrap() = None;
        snapshot = Arc::new(read_route_configuration(&mut client)?);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(generation: i64, changed: bool) -> Arc<PolicyConfiguration> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some((_, snapshot)) = CONFIGURATION.read().unwrap().as_ref()
                && snapshot.generation == generation
                && snapshot.identities.contains_key("cache.example.test") == changed
            {
                return Arc::clone(snapshot);
            }
            assert!(Instant::now() < deadline, "cache did not reload after commit");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn committed_configuration_changes_invalidate_the_cache() -> Result<()> {
        crate::storage::initialize()?;
        route_configuration(true, true)?;
        let initial = wait_for(0, false);

        let mut writer = crate::storage::connect()?;
        let mut listener = crate::storage::connect()?;
        listener.batch_execute(LISTEN)?;
        writer.execute("UPDATE vmotter.edge_policy SET status = NULL WHERE id", &[])?;
        assert!(listener.notifications().timeout_iter(Duration::from_millis(100)).next()?.is_none());
        for _ in 0..100 {
            assert!(Arc::ptr_eq(&initial, &route_configuration(true, true)?));
        }

        let mut update = writer.transaction()?;
        update.execute("UPDATE vmotter.edge_policy SET generation = 1 WHERE id", &[])?;
        assert_eq!(route_configuration(true, true)?.generation, 0);
        update.commit()?;
        wait_for(1, false);

        writer.execute(
            "INSERT INTO vmotter.load_balancer_identities (id, hostname) VALUES ($1, $2)",
            &[&uuid::Uuid::new_v4(), &"cache.example.test"],
        )?;
        wait_for(1, true);
        writer.execute(
            "DELETE FROM vmotter.load_balancer_identities WHERE hostname = $1",
            &[&"cache.example.test"],
        )?;
        let before_disconnect = wait_for(1, false);
        let stopped: bool = writer
            .query_one(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                 WHERE datname = current_database()
                   AND application_name = 'vmotter-edge-policy-cache'",
                &[],
            )?
            .get(0);
        assert!(stopped);
        let deadline = Instant::now() + Duration::from_secs(1);
        while CONFIGURATION.read().unwrap().is_some() {
            assert!(Instant::now() < deadline, "disconnected listener kept its snapshot");
            thread::sleep(Duration::from_millis(10));
        }
        let direct_read = route_configuration(true, true)?;
        assert_eq!(direct_read.generation, 1);
        assert!(!Arc::ptr_eq(&before_disconnect, &direct_read));
        Ok(())
    }
}
