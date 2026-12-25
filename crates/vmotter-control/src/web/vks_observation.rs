use super::*;
use serde_json::json;
use std::collections::BTreeSet;

type Settings = crate::vks::managed_execution::Settings;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    uid: Uuid,
    name: String,
    master: bool,
    ready: bool,
    cpu: Option<f64>,
    used_cpu: Option<f64>,
    memory: Option<f64>,
    used_memory: Option<f64>,
    sampled_ms: Option<i64>,
}

pub(super) async fn collect(settings: Settings, journal: bool) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(5));
    loop {
        interval.tick().await;
        if let Err(error) = collect_one(&settings, journal).await {
            eprintln!("VMOtter managed VKS node collection: {error:#}");
        }
    }
}

async fn collect_one(settings: &Settings, journal: bool) -> Result<()> {
    let work = task::spawn_blocking(move || -> Result<Option<(Value, String, i64)>> {
        Ok(crate::storage::connect()?.query_opt(
            "WITH next AS (
                SELECT c.id,c.control_plane_ca_fingerprint,jsonb_build_object(
                  'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,'generation',c.generation,
                  'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,'management_address',host(h.management_address),
                  'host_key_fingerprint',h.host_key_fingerprint,'kubernetes_version',c.kubernetes_version,
                  'host_revision',h.revision,'phase','verify','mode','inspect','attempt',op.attempts,'node_observe',true
                ) AS work
                FROM vmotter.vks_clusters c
                JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
                    AND op.kind='create' AND op.state='succeeded'
                JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
                JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.revision=op.execution_host_revision
                WHERE c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'
                    AND h.state='eligible' AND c.control_plane_ca_fingerprint IS NOT NULL
                    AND (c.nodes_checked_at IS NULL OR c.nodes_checked_at<now()-interval '30 seconds')
                ORDER BY c.nodes_checked_at NULLS FIRST,c.id LIMIT 1 FOR UPDATE OF c SKIP LOCKED
             )
             UPDATE vmotter.vks_clusters c SET nodes_checked_at=clock_timestamp()
             FROM next n WHERE n.id=c.id
             RETURNING n.work,n.control_plane_ca_fingerprint,
                 floor(extract(epoch FROM c.nodes_checked_at)*1000)::bigint",
            &[],
        )?.map(|row| (row.get(0),row.get(1),row.get(2))))
    }).await??;
    let Some((work, ca, checked_ms)) = work else {
        return Ok(());
    };
    let receipt: Value = timeout(
        Duration::from_secs(18),
        crate::vks::managed_execution::exchange(settings, &work),
    )
    .await??;
    if receipt["outcome"] != "complete" {
        return Ok(());
    }
    ensure!(
        receipt["ca_fingerprint"] == ca
            && [
                "operation_id",
                "cluster_id",
                "generation",
                "machine_id",
                "host_key_fingerprint",
                "phase"
            ]
            .iter()
            .all(|key| receipt[*key] == work[*key]),
        "node observations do not match the registered control plane"
    );
    let nodes: Vec<Node> = serde_json::from_value(receipt["nodes"].clone())?;
    let mut uids = BTreeSet::new();
    ensure!(
        nodes.len() <= 64
            && nodes.iter().all(|node| {
                !node.uid.is_nil()
                    && uids.insert(node.uid)
                    && vmotter_edge::valid_hostname(&node.name)
                    && [node.cpu, node.used_cpu, node.memory, node.used_memory]
                        .into_iter()
                        .flatten()
                        .all(|number| number.is_finite() && number >= 0.0)
            }),
        "invalid managed node observations"
    );
    task::spawn_blocking(move || -> Result<()> {
        let cluster: Uuid = serde_json::from_value(work["cluster_id"].clone())?;
        let generation: i64 = serde_json::from_value(work["generation"].clone())?;
        let host: Uuid = serde_json::from_value(work["host_id"].clone())?;
        let revision: i64 = serde_json::from_value(work["host_revision"].clone())?;
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let accepted = tx.execute(
            "INSERT INTO vmotter.vks_node_observations(cluster_id,generation,checked_at,nodes)
             SELECT c.id,c.generation,c.nodes_checked_at,$6
             FROM vmotter.vks_clusters c
             JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id AND r.host_id=$3
             JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.revision=$4 AND h.state='eligible'
             WHERE c.id=$1 AND c.generation=$2 AND c.control_plane_ca_fingerprint=$5
                 AND c.desired_state='present' AND c.observed_state='ready'
                 AND floor(extract(epoch FROM c.nodes_checked_at)*1000)::bigint=$7
             ON CONFLICT (cluster_id) DO UPDATE SET generation=excluded.generation,
                 checked_at=excluded.checked_at,nodes=excluded.nodes
             WHERE vmotter.vks_node_observations.checked_at<excluded.checked_at",
            &[&cluster,&generation,&host,&revision,&ca,&serde_json::to_value(&nodes)?,&checked_ms],
        )?;
        if accepted==1 && journal {
            let samples: Vec<_> = nodes.iter()
                .filter(|node| node.sampled_ms.is_some_and(|time| (checked_ms-90_000..=checked_ms+18_000).contains(&time))
                    && (node.used_cpu.is_some() || node.used_memory.is_some()))
                .map(|node| json!({
                    "cluster":cluster,"uid":node.uid,"host":node.name,
                    "role":if node.master {"master"} else {"worker"},
                    "sampled_ms":node.sampled_ms,"cpu":node.cpu,"used_cpu":node.used_cpu,
                    "memory":node.memory,"used_memory":node.used_memory,
                })).collect();
            tx.execute(
                "SELECT vmotter.append_observation_journal('installation_metric',NULL,i.id,'vks_node',
                          (sample->>'sampled_ms')::bigint,sample-'sampled_ms')
                 FROM vmotter.fleet_installation i CROSS JOIN jsonb_array_elements($1) sample
                 WHERE i.singleton",
                &[&json!(samples)],
            )?;
        }
        tx.commit()?;
        Ok(())
    }).await?
}
