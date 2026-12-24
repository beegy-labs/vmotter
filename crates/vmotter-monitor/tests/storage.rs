use std::{
    collections::HashMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use vmotter_monitor::storage::{ConnectionSettings, MetricSeries, MetricsStore, StorageError};
use vmotter_observation::{
    Batch, Counter, Counters, Ingest, Kind, Sample, VERSION,
    policy::{Placement, Role, Sender, Snapshot},
};

#[tokio::test]
#[ignore = "requires dedicated ClickHouse database and restricted test accounts"]
async fn writes_only_authorized_batches_and_reads_logical_samples() {
    let connection = |username_key| ConnectionSettings {
        endpoint: std::env::var("VMOTTER_TEST_CLICKHOUSE").unwrap(),
        database: std::env::var("VMOTTER_TEST_CLICKHOUSE_DB").unwrap(),
        username: std::env::var(username_key).unwrap(),
        password_file: PathBuf::from(
            std::env::var_os("VMOTTER_TEST_CLICKHOUSE_PASSWORD_FILE").unwrap(),
        ),
    };
    let store = MetricsStore::new(
        connection("VMOTTER_TEST_CLICKHOUSE_READER"),
        connection("VMOTTER_TEST_CLICKHOUSE_WRITER"),
    )
    .unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let fingerprint = [42; 32];
    let installation = Uuid::from_u128(1);
    let project = Uuid::from_u128(2);
    let resource = Uuid::from_u128(3);
    let policy = Snapshot {
        installation_id: installation,
        revision: 1,
        issued_at_ms: now,
        valid_until_ms: now + 30_000,
        sessions: HashMap::new(),
        senders: HashMap::from([(
            "test-node".into(),
            Sender {
                role: Role::Node,
                host_id: Uuid::from_u128(4),
                certificate_sha256: fingerprint,
                valid_until_ms: now + 30_000,
                host_collector: false,
                service_id: None,
            },
        )]),
        placements: HashMap::from([(
            resource,
            vec![Placement {
                job_id: Uuid::from_u128(5),
                resource_id: resource,
                project_id: project,
                source_id: "test-node".into(),
                generation: 1,
                from_ms: now - 100,
                until_ms: None,
                store_metrics: true,
            }],
        )]),
    };
    let batch = Batch {
        batch_id: Uuid::from_u128(6),
        source_id: "test-node".into(),
        kind: Kind::InstanceMetrics,
        resource_id: resource,
        generation: 1,
        records: vec![Sample {
            event_id: Uuid::from_u128(7),
            sampled_at_ms: now,
            counters: Counters {
                cpu_time_ns: Some(Counter(u64::MAX)),
                ..Default::default()
            },
        }],
    };
    let series = MetricSeries {
        installation_id: installation,
        project_id: project,
        resource_id: resource,
        generation: 1,
    };
    let mut invalid = batch.clone();
    invalid.resource_id = Uuid::from_u128(8);
    invalid.batch_id = Uuid::from_u128(9);
    invalid.records[0].event_id = Uuid::from_u128(10);
    let mixed = Ingest {
        version: VERSION,
        batches: vec![batch.clone(), invalid],
    };
    assert!(matches!(
        store.insert(&mixed, &policy, &fingerprint, now).await,
        Err(StorageError::Policy(_))
    ));
    assert!(store.range(&series, now, now + 1).await.unwrap().is_empty());
    let request = Ingest {
        version: VERSION,
        batches: vec![batch],
    };
    assert!(
        store
            .insert(&request, &policy, &fingerprint, now)
            .await
            .unwrap()
            .confirms(&request)
    );
    assert!(
        store
            .insert(&request, &policy, &fingerprint, now + 1)
            .await
            .unwrap()
            .confirms(&request)
    );
    let rows = store.range(&series, now, now + 1).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].sample.counters.cpu_time_ns, Some(Counter(u64::MAX)));
    assert_eq!(rows[0].first_received_at_ms, now);

    use vmotter_monitor::storage::FleetEventSelection;
    use vmotter_observation::journal::{Entry, Kind as JournalKind};
    let events = [1, 2].map(|id| Entry {
        id,
        kind: JournalKind::Audit,
        project_id: None,
        resource_id: resource,
        action: "fleet_host_event".into(),
        occurred_at_ms: now as i64,
        data: Some(serde_json::json!({
            "id": id, "actor": "operator", "worker_name": "Node A", "region_id": "unassigned"
        }).to_string()),
    });
    store.insert_journal(installation, &events).await.unwrap();
    store.insert_journal(installation, &events).await.unwrap();
    let mut selection = FleetEventSelection {
        region: "unassigned", search: "node a", host: resource,
        anchor: 0, event: 0, offset: 0, recent: false,
    };
    let page = store.fleet_events(installation, &selection).await.unwrap();
    assert_eq!(page["anchor"], 2);
    assert_eq!(page["total"], 2);
    assert_eq!(page["rows"][0]["id"], 2);
    selection.anchor = 1;
    let page = store.fleet_events(installation, &selection).await.unwrap();
    assert_eq!(page["total"], 1);
    assert_eq!(page["rows"][0]["id"], 1);
    let other = store.fleet_events(Uuid::from_u128(9), &selection).await.unwrap();
    assert!(other["rows"].as_array().unwrap().is_empty());
}
