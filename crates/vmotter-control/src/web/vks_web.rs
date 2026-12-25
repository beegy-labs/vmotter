use super::*;
use std::net::SocketAddrV4;
use vmotter_edge::{HttpLoadBalancer, MAX_BALANCER_TARGETS, RouteValidity};

type Settings = crate::vks::managed_execution::Settings;
type Routes = (Vec<HttpLoadBalancer>, BTreeMap<SocketAddrV4, Uuid>);

pub(super) async fn observe(settings: Settings) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(5));
    loop {
        interval.tick().await;
        if let Err(error) = refresh(&settings).await {
            eprintln!("VMOtter managed VKS web observation: {error:#}");
        }
    }
}

async fn refresh(settings: &Settings) -> Result<()> {
    let Some(suffix) = settings.web_suffix.clone() else { return Ok(()) };
    let work = task::spawn_blocking(move || -> Result<Option<(Uuid, Value, String)>> {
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
             FROM eligible e WHERE e.id=c.id RETURNING c.id,e.work,e.control_plane_ca_fingerprint",
            &[&suffix],
        )?.map(|row| (row.get(0),row.get(1),row.get(2))))
    }).await??;
    let Some((cluster, work, ca)) = work else { return Ok(()) };
    let proof: Value = timeout(Duration::from_secs(10),crate::vks::managed_execution::exchange(settings,&work)).await??;
    if proof["outcome"] != "complete" {
        return Ok(());
    }
    ensure!(
        proof["ca_fingerprint"] == ca
            && ["operation_id","cluster_id","generation","machine_id","host_key_fingerprint","phase","web_hostname"]
                .iter().all(|key| proof[*key] == work[*key]),
        "managed Gateway proof does not match its cluster"
    );
    let node_port = proof["node_port"].as_i64().filter(|port| (30000..=32767).contains(port))
        .context("invalid managed Gateway NodePort")? as i32;
    let workers = proof["workers"].as_array().filter(|items| items.len()<=32)
        .context("invalid managed Gateway worker evidence")?;
    let workers = Value::Array(workers.clone());
    let subnets: Vec<_> = settings.worker_subnets.iter().copied().collect();
    task::spawn_blocking(move || -> Result<()> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let identity = tx.query_opt(
            "SELECT c.generation FROM vmotter.vks_clusters c
             JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
             WHERE c.id=$1 AND c.desired_state='present' AND c.observed_state='ready'
               AND c.generation=$2 AND c.web_hostname=$3 AND c.control_plane_ca_fingerprint=$4
               AND h.state='eligible' AND h.revision=$5 AND h.machine_id=$6 FOR SHARE OF c,h",
            &[&cluster,&work["generation"].as_i64(),&work["web_hostname"].as_str(),&ca,
              &work["host_revision"].as_i64(),&work["machine_id"].as_str().context("missing host machine ID")?.parse::<Uuid>()?],
        )?;
        if identity.is_none() { return Ok(()) }
        tx.execute("UPDATE vmotter.vks_web_targets SET observed_until=0 WHERE cluster_id=$1",&[&cluster])?;
        tx.execute(
            "INSERT INTO vmotter.vks_web_targets(port_id,cluster_id,generation,vm_id,node_uid,node_port,observed_until)
             SELECT DISTINCT i.port_id,i.cluster_id,i.generation,i.vm_id,i.node_uid,$2,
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
             WHERE vmotter.vks_web_targets.cluster_id=excluded.cluster_id",
            &[&cluster,&node_port,&workers,&subnets],
        )?;
        tx.commit()?;
        Ok(())
    }).await??;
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
