use super::*;
use std::collections::BTreeSet;
use std::net::SocketAddrV4;
use vmotter_edge::{HttpLoadBalancer, MAX_BALANCER_TARGETS, RouteValidity};

type Settings = crate::vks::managed_execution::Settings;
type Routes = (Vec<HttpLoadBalancer>, BTreeMap<SocketAddrV4, Uuid>);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AliasRequest {
    uid: Uuid,
    name: String,
    hostname: String,
    generation: i64,
}

impl AliasRequest {
    fn valid(&self, api_suffix: &str, web_suffix: &str) -> bool {
        self.generation > 0
            && !self.uid.is_nil()
            && self.name.len() <= 57
            && !self.name.contains('.')
            && vmotter_edge::valid_hostname(&self.name)
            && self.hostname.contains('.')
            && vmotter_edge::valid_hostname(&self.hostname)
            && self.hostname.rsplit('.').next().is_some_and(|label| label.bytes().any(|c| c.is_ascii_alphabetic()))
            && ![api_suffix, web_suffix, "localhost", "local", "internal"].iter()
                .any(|suffix| self.hostname == *suffix || self.hostname.strip_suffix(suffix).is_some_and(|p| p.ends_with('.')))
    }
}

pub(super) async fn observe(settings: Settings) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(5));
    loop {
        interval.tick().await;
        if let Err(error) = refresh(&settings).await {
            eprintln!("VMOtter managed VKS web observation: {error:#}");
        }
    }
}

// A busy host can return a bare pending receipt before it runs the probe.
// Keep both attempts inside the original deadline. Never replay alias cleanup.
async fn inspect_gateway<F, Fut>(work: &Value, mut exchange: F, delay: Duration) -> Result<Value>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let first = exchange().await?;
    if work["mode"] != "inspect" || work["phase"] != "verify"
        || work["gateway_observe"] != true || work.get("gateway_alias_cleanup").is_some()
        || first["outcome"] != "pending" || !first["aliases"].is_null()
        || !first["ca_fingerprint"].is_null()
        || !["operation_id", "cluster_id", "generation", "machine_id", "host_key_fingerprint", "phase"]
            .iter().all(|key| !work[*key].is_null() && first[*key] == work[*key])
    {
        return Ok(first);
    }
    tokio::time::sleep(delay).await;
    let second = exchange().await?;
    eprintln!("VMOtter managed Gateway read-only retry complete={}", second["outcome"] == "complete");
    Ok(second)
}

async fn refresh(settings: &Settings) -> Result<()> {
    let Some(suffix) = settings.web_suffix.clone() else { return Ok(()) };
    let requested_suffix = suffix.clone();
    let work = task::spawn_blocking(move || -> Result<Option<(Uuid, Value, String, String)>> {
        Ok(crate::storage::connect()?.query_opt(
            "WITH eligible AS (
                 SELECT c.id,c.control_plane_ca_fingerprint,jsonb_build_object(
                    'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,'generation',c.generation,
                    'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,'management_address',host(h.management_address),
                    'host_key_fingerprint',h.host_key_fingerprint,'kubernetes_version',c.kubernetes_version,
                    'host_revision',h.revision,'phase','verify','mode','inspect','attempt',op.attempts,
                    'web_hostname',c.web_hostname,'gateway_observe',true) AS work
                 FROM vmotter.vks_clusters c JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id
                   AND op.generation=c.generation AND op.kind='create' AND op.state='succeeded'
                 JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
                 JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
                   AND h.state='eligible' AND h.revision=op.execution_host_revision
                 WHERE c.desired_state='present' AND c.observed_state='ready' AND c.control_plane_ca_fingerprint IS NOT NULL
                   AND c.web_hostname='vks-'||replace(c.id::text,'-','')||'.'||$1::text
                   AND (c.web_checked_at IS NULL OR c.web_checked_at<clock_timestamp()-interval '15 seconds')
                 ORDER BY c.web_checked_at NULLS FIRST,c.id LIMIT 1 FOR UPDATE OF c SKIP LOCKED
             )
             UPDATE vmotter.vks_clusters c SET web_checked_at=clock_timestamp()
             FROM eligible e WHERE e.id=c.id RETURNING c.id,e.work,e.control_plane_ca_fingerprint,c.web_checked_at::text",
            &[&requested_suffix],
        )?.map(|row| (row.get(0),row.get(1),row.get(2),row.get(3))))
    }).await??;
    let Some((cluster, mut work, ca, checked_at)) = work else { return Ok(()) };
    if !settings.web_alias_edge_addresses.is_empty() {
        let retired = task::spawn_blocking(move || -> Result<Vec<Uuid>> {
            Ok(crate::storage::connect()?.query(
                "SELECT o.route_uid FROM vmotter.vks_web_alias_owners o
                 WHERE o.cluster_id=$1 AND o.verified_until+interval '65 seconds'<clock_timestamp()
                   AND NOT EXISTS (SELECT 1 FROM vmotter.vks_web_alias_requests a
                       WHERE a.cluster_id=o.cluster_id AND a.route_uid=o.route_uid
                         AND a.observed_until>clock_timestamp())
                 ORDER BY o.verified_until DESC LIMIT 24",
                &[&cluster],
            )?.into_iter().map(|row| row.get(0)).collect())
        }).await??;
        if !retired.is_empty() {
            work["mode"] = "apply".into();
            work["gateway_alias_cleanup"] = serde_json::to_value(retired)?;
        }
    }
    let proof = timeout(
        Duration::from_secs(14),
        inspect_gateway(&work, || crate::vks::managed_execution::exchange(settings, &work),
                        Duration::from_secs(2)),
    ).await??;
    let gateway_ready = proof["outcome"] == "complete";
    if !gateway_ready && (proof["outcome"] != "pending" || proof["aliases"].is_null()) {
        return Ok(());
    }
    ensure!(
        proof["ca_fingerprint"] == ca
            && ["operation_id","cluster_id","generation","machine_id","host_key_fingerprint","phase","web_hostname"]
                .iter().all(|key| proof[*key] == work[*key]),
        "managed Gateway proof does not match its cluster"
    );
    let aliases = proof.get("aliases").map(|aliases| {
        let aliases: Vec<AliasRequest> = serde_json::from_value(aliases.clone())?;
        ensure!(aliases.len() <= 24, "too many managed Gateway aliases");
        Ok::<_, anyhow::Error>(aliases.into_iter().filter(|alias| {
            alias.valid(settings.api_suffix.as_deref().unwrap_or(""), &suffix)
        }).collect::<Vec<_>>())
    }).transpose()?;
    let gateway = if gateway_ready {
        let node_port = proof["node_port"].as_i64().filter(|port| (30000..=32767).contains(port))
            .context("invalid managed Gateway NodePort")? as i32;
        let workers = proof["workers"].as_array().filter(|items| items.len() <= 32)
            .context("invalid managed Gateway worker evidence")?;
        Some((node_port, Value::Array(workers.clone())))
    } else {
        None
    };
    let subnets: Vec<_> = settings.worker_subnets.iter().copied().collect();
    let refreshed_subnets = task::spawn_blocking(move || -> Result<BTreeSet<Uuid>> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let identity = tx.query_opt(
            "SELECT c.generation FROM vmotter.vks_clusters c
             JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
             WHERE c.id=$1 AND c.desired_state='present' AND c.observed_state='ready'
               AND c.generation=$2 AND c.web_hostname=$3 AND c.control_plane_ca_fingerprint=$4
               AND h.state='eligible' AND h.revision=$5 AND h.machine_id=$6 AND c.web_checked_at=$7::text::timestamptz FOR UPDATE OF c FOR SHARE OF h",
            &[&cluster,&work["generation"].as_i64(),&work["web_hostname"].as_str(),&ca,
              &work["host_revision"].as_i64(),&work["machine_id"].as_str().context("missing host machine ID")?.parse::<Uuid>()?,&checked_at],
        )?;
        if identity.is_none() { return Ok(BTreeSet::new()) }
        if let Some(aliases) = aliases {
            let generation = work["generation"].as_i64().context("missing cluster generation")?;
            reconcile_alias_requests(&mut tx, cluster, generation, &aliases)?;
        }
        let Some((node_port, workers)) = gateway else {
            tx.commit()?;
            return Ok(BTreeSet::new());
        };
        let refreshed_subnets = reconcile_gateway(&mut tx, cluster, node_port, &workers, &subnets)?;
        tx.commit()?;
        Ok(refreshed_subnets)
    }).await??;
    super::managed_network::refresh_web_bridges(refreshed_subnets);
    Ok(())
}

pub(super) fn reconcile_gateway(
    tx: &mut postgres::Transaction<'_>,
    cluster: Uuid,
    node_port: i32,
    workers: &Value,
    subnets: &[Uuid],
) -> Result<BTreeSet<Uuid>> {
    tx.execute("UPDATE vmotter.vks_web_targets SET observed_until=0 WHERE cluster_id=$1",&[&cluster])?;
    let refreshed = tx.query(
        "WITH refreshed AS (
         INSERT INTO vmotter.vks_web_targets(port_id,cluster_id,generation,vm_id,node_uid,node_port,observed_until)
         SELECT DISTINCT i.port_id,i.cluster_id,i.generation,i.vm_id,i.node_uid,$2::integer,
            least(i.expires_at,floor(extract(epoch FROM clock_timestamp()))::bigint+45)
         FROM vmotter.vks_web_inventory i
         JOIN jsonb_to_recordset($3::jsonb) AS n(uid uuid,vm_id uuid,subnet_id uuid)
           ON n.uid=i.node_uid AND n.vm_id=i.vm_id AND n.subnet_id=i.subnet_id
         WHERE i.cluster_id=$1 AND i.subnet_id=ANY($4)
         ON CONFLICT (port_id) DO UPDATE SET generation=excluded.generation,vm_id=excluded.vm_id,node_uid=excluded.node_uid,
            node_port=excluded.node_port,observed_until=excluded.observed_until,
            bridge_until=CASE WHEN (vmotter.vks_web_targets.generation,vmotter.vks_web_targets.vm_id,
                vmotter.vks_web_targets.node_uid,vmotter.vks_web_targets.node_port)
              =(excluded.generation,excluded.vm_id,excluded.node_uid,excluded.node_port)
              THEN vmotter.vks_web_targets.bridge_until ELSE 0 END
         WHERE vmotter.vks_web_targets.cluster_id=excluded.cluster_id
         RETURNING port_id
         )
         SELECT DISTINCT p.subnet_id FROM refreshed r
         JOIN vmotter.network_ports p ON p.id=r.port_id",
        &[&cluster, &node_port, workers, &subnets],
    )?;
    Ok(refreshed.into_iter().map(|row| row.get(0)).collect())
}

fn reconcile_alias_requests(
    tx: &mut postgres::Transaction<'_>,
    cluster: Uuid,
    generation: i64,
    aliases: &[AliasRequest],
) -> Result<()> {
    let snapshot = serde_json::to_value(aliases)?;
    tx.execute(
        "DELETE FROM vmotter.vks_web_alias_requests a WHERE a.cluster_id=$1
         AND NOT EXISTS (
            SELECT 1 FROM jsonb_to_recordset($2::jsonb) AS r(hostname text, uid uuid)
            WHERE r.hostname=a.hostname AND r.uid=a.route_uid
         )",
        &[&cluster, &snapshot],
    )?;
    tx.execute(
        "INSERT INTO vmotter.vks_web_alias_requests
            (cluster_id,hostname,cluster_generation,route_uid,route_name,route_generation,observed_until)
         SELECT $1,hostname,$2,uid,name,generation,clock_timestamp()+interval '90 seconds'
         FROM jsonb_to_recordset($3::jsonb) AS r(hostname text,uid uuid,name text,generation bigint)
         ON CONFLICT (cluster_id,hostname,route_uid) DO UPDATE SET
            cluster_generation=excluded.cluster_generation,route_name=excluded.route_name,
            route_generation=excluded.route_generation,observed_until=excluded.observed_until,
                ownership_challenge=CASE WHEN vks_web_alias_requests.cluster_generation=excluded.cluster_generation
                    THEN vks_web_alias_requests.ownership_challenge ELSE gen_random_uuid() END",
        &[&cluster, &generation, &snapshot],
    )?;
    Ok(())
}

pub(super) fn routes(settings: &Settings, observed: u64) -> Result<Routes> {
    let Some(suffix) = settings.web_suffix.as_deref() else { return Ok(Default::default()) };
    let subnets: Vec<_> = settings.worker_subnets.iter().copied().collect();
    let now = crate::clock::epoch_seconds()?;
    let rows = crate::storage::connect()?.query(
        "SELECT i.web_hostname,host(i.address),i.subnet_id,t.node_port,
            least(t.observed_until,t.bridge_until,i.expires_at) AS expiry
         FROM vmotter.vks_web_inventory i JOIN vmotter.vks_web_targets t
             ON t.port_id=i.port_id AND t.cluster_id=i.cluster_id AND t.generation=i.generation
             AND t.vm_id=i.vm_id AND t.node_uid=i.node_uid
         WHERE least(t.observed_until,t.bridge_until,i.expires_at)>$1
           AND i.web_hostname='vks-'||replace(i.cluster_id::text,'-','')||'.'||$2::text AND i.subnet_id=ANY($3)
         ORDER BY i.web_hostname,expiry DESC,i.port_id",
        &[&i64::try_from(now)?,&suffix,&subnets],
    )?;
    let mut pools: BTreeMap<String,HttpLoadBalancer> = BTreeMap::new();
    let mut approvals = BTreeMap::new();
    for row in rows {
        let hostname: String = row.get(0);
        let socket = SocketAddrV4::new(row.get::<_,String>(1).parse()?,u16::try_from(row.get::<_,i32>(3))?);
        let until = u64::try_from(row.get::<_,i64>(4))?.min(observed.saturating_add(60));
        if until <= now { continue }
        let pool = pools.entry(hostname.clone()).or_insert_with(|| HttpLoadBalancer {
            hostname,targets:Vec::new(),resource_id:None,public:true,private_hostname:None,
            validity:Some(RouteValidity {from:observed.saturating_sub(2),until}),
        });
        if pool.targets.len() < MAX_BALANCER_TARGETS && !pool.targets.contains(&socket) {
            pool.targets.push(socket);
            if let Some(validity) = &mut pool.validity {
                validity.until = validity.until.min(until);
            }
            approvals.insert(socket,row.get(2));
        }
    }
    Ok((pools.into_values().collect(),approvals))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retry_only_a_matching_pending_inspection_once() -> Result<()> {
        let work = serde_json::json!({
            "mode":"inspect","gateway_observe":true,"phase":"verify","operation_id":"o",
            "cluster_id":"c","generation":3,"machine_id":"m","host_key_fingerprint":"h"
        });
        let mut pending = work.clone();
        pending["outcome"] = "pending".into();
        pending["ca_fingerprint"] = Value::Null;
        for (key, value, expected) in [
            ("outcome", Value::from("pending"), 2),
            ("outcome", Value::from("complete"), 1),
            ("outcome", Value::from("blocked"), 1),
            ("generation", Value::from(4), 1),
            ("aliases", serde_json::json!([]), 1),
            ("ca_fingerprint", Value::from("known"), 1),
        ] {
            let mut first = pending.clone();
            first[key] = value;
            let mut calls = 0;
            let proof = inspect_gateway(&work, || {
                calls += 1;
                std::future::ready(Ok(if calls == 1 { first.clone() } else { pending.clone() }))
            }, Duration::ZERO).await?;
            assert_eq!(calls, expected);
            assert_eq!(proof, first);
        }
        let mut cleanup = work.clone();
        cleanup["mode"] = "apply".into();
        cleanup["gateway_alias_cleanup"] = serde_json::json!(["route"]);
        let mut calls = 0;
        inspect_gateway(&cleanup, || {
            calls += 1;
            std::future::ready(Ok(pending.clone()))
        }, Duration::ZERO).await?;
        assert_eq!(calls, 1);
        let mut ready = pending.clone();
        ready["outcome"] = "complete".into();
        let mut replies = [pending, ready.clone()].into_iter();
        let proof = inspect_gateway(&work, || std::future::ready(Ok(replies.next().unwrap())),
                                    Duration::ZERO).await?;
        assert_eq!(proof, ready);
        Ok(())
    }

    #[test]
    fn alias_claims_exclude_reserved_names_and_addresses() {
        let mut claim = AliasRequest {
            uid: Uuid::new_v4(),
            name: "tenant".into(),
            hostname: "app.example.net".into(),
            generation: 1,
        };
        assert!(claim.valid("api.example.org", "web.example.org"));
        for name in ["*.example.net", "api.example.org", "test.web.example.org", "127.0.0.1",
                     "foo.internal", "example", "foo..example.net"] {
            claim.hostname = name.into();
            assert!(!claim.valid("api.example.org", "web.example.org"), "{name}");
        }
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn alias_snapshots_track_route_recreation_and_allow_unverified_competition() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let mut cluster = || -> Result<Uuid> {
            Ok(tx.query_one(
                "INSERT INTO vmotter.vks_clusters(kind,name,desired_state)
                 VALUES ('observe_only','alias-fixture','present') RETURNING id",
                &[],
            )?.get(0))
        };
        let first = cluster()?;
        let second = cluster()?;
        let mut request = AliasRequest {
            uid: Uuid::new_v4(),
            name: "app".into(),
            hostname: "app.example.net".into(),
            generation: 1,
        };
        let previous = request.uid;
        reconcile_alias_requests(&mut tx, first, 1, std::slice::from_ref(&request))?;
        let challenge = |tx: &mut postgres::Transaction<'_>, cluster| -> Result<Uuid> {
            Ok(tx.query_one(
                "SELECT ownership_challenge FROM vmotter.vks_web_alias_requests WHERE cluster_id=$1",
                &[&cluster],
            )?.get(0))
        };
        let issued = challenge(&mut tx, first)?;
        reconcile_alias_requests(&mut tx, first, 1, std::slice::from_ref(&request))?;
        assert_eq!(issued, challenge(&mut tx, first)?);
        reconcile_alias_requests(&mut tx, first, 2, std::slice::from_ref(&request))?;
        assert_ne!(issued, challenge(&mut tx, first)?);
        request.uid = Uuid::new_v4();
        reconcile_alias_requests(&mut tx, second, 1, std::slice::from_ref(&request))?;
        reconcile_alias_requests(&mut tx, first, 2, std::slice::from_ref(&request))?;
        assert_eq!(tx.query_one("SELECT count(*) FROM vmotter.vks_web_alias_requests", &[])?.get::<_, i64>(0), 2);
        assert_eq!(tx.query_one("SELECT count(*) FROM vmotter.vks_web_alias_requests WHERE route_uid=$1",
            &[&previous])?.get::<_, i64>(0), 0);
        reconcile_alias_requests(&mut tx, first, 2, &[])?;
        assert_eq!(tx.query_one("SELECT cluster_id FROM vmotter.vks_web_alias_requests", &[])?.get::<_, Uuid>(0), second);
        Ok(())
    }
}
