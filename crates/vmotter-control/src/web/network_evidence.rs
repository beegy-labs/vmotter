use super::{MONITOR_PAGE_SIZE, previous_offset};
use super::{
    ApiError, App, internal,
    observation_store::{self, Collection},
};
use anyhow::{Result, ensure};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};
use uuid::Uuid;
use vmotter_worker::{LinkState, PORT_PROBE_BATCH, PortCheck, PortEvidence};

const PROBE_INTERVAL: Duration = Duration::from_secs(30);
const CONCURRENT_HOSTS: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    host_id: Uuid,
    vm_id: Uuid,
    bridge: String,
    tap: String,
    cluster_id: Option<String>,
    node_uid: Option<Uuid>,
}

pub(super) async fn bind(
    State(app): State<App>,
    Path(port): Path<Uuid>,
    Json(binding): Json<Binding>,
) -> Result<StatusCode, ApiError> {
    if binding.vm_id.is_nil() || binding.cluster_id.is_some() != binding.node_uid.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Specify a VM UUID and, for a Kubernetes node, both cluster ID and node UID.",
        ));
    }
    let identity = PortCheck {
        id: port,
        vm_id: binding.vm_id,
        bridge: binding.bridge.clone(),
        tap: binding.tap.clone(),
        mac: "02:00:00:00:00:01".into(),
    };
    identity.validate().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Use a managed bridge and tap name.",
        )
    })?;
    if let (Some(cluster), Some(node)) = (&binding.cluster_id, binding.node_uid) {
        let observed = super::admin_fleet::cluster_vm_links(&app, Some(cluster))?;
        let uid = node.to_string();
        let vm = binding.vm_id.to_string();
        if !observed.as_array().is_some_and(|links| {
            links.iter().any(|link| {
                link["cluster"] == cluster.as_str() && link["uid"] == uid && link["vm"] == vm
            })
        }) {
            return Err((
                StatusCode::CONFLICT,
                "The cluster report does not link this node UID to the VM UUID.",
            ));
        }
    }
    let hosts: Vec<_> = app.config.workers.keys().cloned().collect();
    tokio::task::spawn_blocking(move || {
        let mut client = crate::storage::connect().map_err(internal)?;
        let mut tx = client.transaction().map_err(internal)?;
        if tx.query_opt(
            "SELECT p.id FROM vmotter.network_ports p JOIN vmotter.subnets s ON s.id=p.subnet_id
             JOIN vmotter.fleet_hosts h ON h.id=$2
             JOIN vmotter.fleet_sites site ON site.id=h.site_id AND site.zone_id=s.zone_id
             WHERE p.id=$1 AND p.released_at IS NULL AND h.worker_name=ANY($3::text[])
             FOR UPDATE OF p",
            &[&port, &binding.host_id, &hosts],
        ).map_err(internal)?.is_none() {
            return Err((StatusCode::CONFLICT, "Select an active reserved port and a configured host in its subnet's Zone."));
        }
        let registered = tx.execute(
            "INSERT INTO vmotter.network_port_bindings (port_id, host_id, vm_id, bridge, tap, cluster_id, node_uid)
             VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING",
            &[&port,&binding.host_id,&binding.vm_id,&binding.bridge,&binding.tap,&binding.cluster_id,&binding.node_uid],
        ).map_err(internal)?;
        if registered == 0 && tx.query_opt(
            "SELECT id FROM vmotter.network_port_bindings
             WHERE port_id=$1 AND host_id=$2 AND vm_id=$3 AND bridge=$4 AND tap=$5
                 AND cluster_id IS NOT DISTINCT FROM $6 AND node_uid IS NOT DISTINCT FROM $7",
            &[&port,&binding.host_id,&binding.vm_id,&binding.bridge,&binding.tap,&binding.cluster_id,&binding.node_uid],
        ).map_err(internal)?.is_none() {
            return Err((StatusCode::CONFLICT, "The port or host tap is already registered to a different NIC."));
        }
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    }).await.map_err(internal)?
}

fn targets() -> Result<BTreeMap<String, Vec<PortCheck>>> {
    let mut output = BTreeMap::<String, Vec<PortCheck>>::new();
    for row in crate::storage::connect()?.query(
        "SELECT h.worker_name,b.id,b.vm_id,b.bridge,b.tap,p.mac::text
         FROM vmotter.network_port_bindings b JOIN vmotter.network_ports p ON p.id=b.port_id
         JOIN vmotter.fleet_hosts h ON h.id=b.host_id
         WHERE p.released_at IS NULL ORDER BY h.worker_name,b.id",
        &[],
    )? {
        output.entry(row.get(0)).or_default().push(PortCheck {
            id: row.get(1),
            vm_id: row.get(2),
            bridge: row.get(3),
            tap: row.get(4),
            mac: row.get(5),
        });
    }
    Ok(output)
}

pub(super) async fn collect(app: App) {
    let mut tick = observation_store::poll_interval(app.config.shared_observations, PROBE_INTERVAL);
    loop {
        tick.tick().await;
        let targets = match tokio::task::spawn_blocking(targets).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                eprintln!("VMOtter NIC targets: {error:#}");
                continue;
            }
            Err(error) => {
                eprintln!("VMOtter NIC targets task: {error:#}");
                continue;
            }
        };
        let mut targets = targets;
        if app.config.shared_observations {
            match observation_store::due("nic", targets.keys().cloned().collect(), PROBE_INTERVAL)
                .await
            {
                Ok(names) => {
                    let names: std::collections::HashSet<_> = names.into_iter().collect();
                    targets.retain(|name, _| names.contains(name));
                }
                Err(error) => {
                    eprintln!("VMOtter NIC observation schedule: {error:#}");
                    continue;
                }
            }
        }
        let mut pending = targets.into_iter();
        let mut probes = tokio::task::JoinSet::new();
        loop {
            while probes.len() < CONCURRENT_HOSTS {
                let Some((name, checks)) = pending.next() else {
                    break;
                };
                if app.config.workers.contains_key(&name) {
                    let app = app.clone();
                    probes.spawn(async move {
                        if let Err(error) = collect_worker(&app, &name, &checks).await {
                            eprintln!("VMOtter NIC evidence for {name}: {error:#}");
                        }
                    });
                }
            }
            if probes.join_next().await.is_none() {
                break;
            }
        }
    }
}

async fn collect_worker(app: &App, name: &str, checks: &[PortCheck]) -> Result<()> {
    let lease =
        Collection::begin(app.config.shared_observations, "nic", name, PROBE_INTERVAL).await?;
    if matches!(lease, Collection::Skip) {
        return Ok(());
    }
    let mut states = Vec::with_capacity(checks.len());
    for batch in checks.chunks(PORT_PROBE_BATCH) {
        let outcome = probe_batch(app, name, batch).await;
        if let Err(error) = &outcome {
            eprintln!("VMOtter NIC probe for {name}: {error:#}");
        }
        states.extend(batch.iter().map(|check| {
            outcome
                .as_ref()
                .ok()
                .and_then(|rows| rows.get(&check.id))
                .copied()
                .unwrap_or(LinkState::Unknown)
                .as_str()
        }));
    }
    let ids: Vec<_> = checks.iter().map(|check| check.id).collect();
    match lease {
        Collection::Shared(lease) => {
            lease
                .finish(move |client, kind, source| {
                    let mut tx = client.transaction()?;
                    save_evidence(&mut tx, &ids, &states)?;
                    observation_store::record(&mut tx, kind, source, Some(json!(true)))?;
                    tx.commit()?;
                    Ok(())
                })
                .await
        }
        Collection::Local => {
            tokio::task::spawn_blocking(move || save_evidence(&mut crate::storage::connect()?, &ids, &states))
                .await?
        }
        Collection::Skip => unreachable!("skip returned before worker probes"),
    }
}

async fn probe_batch(
    app: &App,
    name: &str,
    batch: &[PortCheck],
) -> Result<HashMap<Uuid, LinkState>> {
    let command = serde_json::to_string(batch)?;
    super::worker_command(
        &app.config,
        &app.config.workers[name],
        &["port-inventory", "--checks", &command],
        15,
    )
    .await
    .and_then(|response| {
        let rows: Vec<PortEvidence> = serde_json::from_slice(&response)?;
        let rows: HashMap<_, _> = rows.into_iter().map(|row| (row.id, row.state)).collect();
        ensure!(
            rows.len() == batch.len() && batch.iter().all(|check| rows.contains_key(&check.id)),
            "worker did not report every requested NIC identity"
        );
        Ok(rows)
    })
}

fn save_evidence(
    db: &mut impl postgres::GenericClient,
    ids: &[Uuid],
    states: &[&str],
) -> Result<()> {
    db.execute(
            "INSERT INTO vmotter.network_port_evidence (binding_id,state,observed_at,last_confirmed_at)
             SELECT b.id,s.state,now(),CASE WHEN s.state='connected' THEN now() END
             FROM unnest($1::uuid[],$2::text[]) s(id,state)
             JOIN vmotter.network_port_bindings b ON b.id=s.id
             ON CONFLICT (binding_id) DO UPDATE SET state=excluded.state, observed_at=excluded.observed_at,
                last_confirmed_at=coalesce(excluded.last_confirmed_at,network_port_evidence.last_confirmed_at)",
            &[&ids,&states],
        )?;
    Ok(())
}

pub(super) const OBSERVED_PORTS: &str = "
    WITH registered AS (
        SELECT p.id AS port_id,p.address::text,p.mac::text,s.name AS subnet,s.id AS subnet_id,
               v.id AS vpc_id,v.name AS vpc,r.name AS region,r.id AS region_id,z.name AS zone,
               b.vm_id,b.bridge,b.tap,b.cluster_id,b.node_uid,h.worker_name,h.id AS host_id,
               e.observed_at,e.last_confirmed_at,
               CASE WHEN b.id IS NULL THEN 'reserved'
                    WHEN site.zone_id IS DISTINCT FROM s.zone_id THEN 'mismatch'
                    WHEN h.worker_name <> ALL($1::text[]) OR e.observed_at IS NULL THEN 'unknown'
                    WHEN e.observed_at <= now() - INTERVAL '90 seconds' THEN 'stale'
                    ELSE e.state END AS state
        FROM vmotter.network_ports p JOIN vmotter.subnets s ON s.id=p.subnet_id
        JOIN vmotter.vpcs v ON v.id=s.vpc_id JOIN vmotter.network_regions r ON r.id=s.region_id
        JOIN vmotter.network_zones z ON z.id=s.zone_id
        LEFT JOIN vmotter.network_port_bindings b ON b.port_id=p.id
        LEFT JOIN vmotter.fleet_hosts h ON h.id=b.host_id
        LEFT JOIN vmotter.fleet_sites site ON site.id=h.site_id
        LEFT JOIN vmotter.network_port_evidence e ON e.binding_id=b.id
        WHERE p.released_at IS NULL
    ), scoped AS (
        SELECT * FROM registered p WHERE ($4::text IS NULL OR p.region_id::text=$4) AND ($2::text IS NULL OR (
            p.cluster_id=$2 AND EXISTS (
                SELECT 1 FROM jsonb_to_recordset($3::jsonb) AS k(cluster text, uid text, vm text)
                WHERE k.cluster=p.cluster_id AND k.uid=p.node_uid::text AND k.vm=p.vm_id::text
            )
        ))
    )
";

pub(super) fn totals(
    hosts: Vec<String>,
    scope: Option<String>,
    region: Option<String>,
    links: Value,
) -> Result<Value> {
    Ok(crate::storage::connect()?
        .query_one(
            &format!(
                "{OBSERVED_PORTS}
            SELECT jsonb_build_object(
                'registered_zones', (SELECT count(*) FROM vmotter.network_zones WHERE $4::text IS NULL OR region_id::text=$4),
                'registered_vpcs', (SELECT count(*) FROM vmotter.vpcs WHERE $4::text IS NULL OR region_id::text=$4),
                'connected_vpcs', count(DISTINCT vpc_id) FILTER (WHERE state='connected'),
                'connected_ports', count(*) FILTER (WHERE state='connected'),
                'bound_ports', count(*) FILTER (WHERE vm_id IS NOT NULL),
                'mismatched_ports', count(*) FILTER (WHERE state='mismatch'),
                'stale_ports', count(*) FILTER (WHERE state='stale'),
                'inactive_ports', count(*) FILTER (WHERE state='inactive'),
                'missing_ports', count(*) FILTER (WHERE state='missing'),
                'unverified_ports', count(*) FILTER (WHERE state IN ('unknown','stale','mismatch'))
            ) FROM scoped"
            ),
            &[&hosts, &scope, &links, &region],
        )?
        .get(0))
}

#[derive(Deserialize)]
pub(super) struct Browse {
    region: Option<String>,
    cluster: Option<String>,
    vpc: Option<Uuid>,
    q: Option<String>,
    offset: Option<i64>,
    status: Option<String>,
}

const NETWORK_PAGES: &str = "
    , inventory AS (
        SELECT v.id AS vpc_id,v.name AS vpc,v.project_id,r.name AS region,
               s.id AS subnet_id,s.name AS subnet,s.prefix::text,s.external_dhcp,z.name AS zone
        FROM vmotter.vpcs v JOIN vmotter.network_regions r ON r.id=v.region_id
        LEFT JOIN vmotter.subnets s ON s.vpc_id=v.id
        LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
        WHERE ($4::text IS NULL OR r.id::text=$4)
          AND ($5::uuid IS NULL OR v.id=$5)
    ), stats AS (
        SELECT subnet_id,count(*) AS port_count,
               count(*) FILTER (WHERE state='connected') AS connected_ports,
               count(*) FILTER (WHERE state='reserved') AS reserved_ports,
               count(*) FILTER (WHERE state IN ('unknown','stale','mismatch')) AS unverified_ports,
               count(*) FILTER (WHERE $6='' OR state=$6) AS matching_ports,
               max(last_confirmed_at) AS last_confirmed_at
        FROM scoped GROUP BY subnet_id
    ), linked_nodes AS (
        SELECT DISTINCT p.vpc_id,p.subnet_id,k.cluster,k.uid,k.vm,k.running_pods
        FROM scoped p JOIN jsonb_to_recordset($3::jsonb) AS k(cluster text, uid text, vm text, running_pods bigint)
             ON k.cluster=p.cluster_id AND k.uid=p.node_uid::text AND k.vm=p.vm_id::text
        WHERE p.state='connected' AND ($5::uuid IS NULL OR p.vpc_id=$5)
    ),
";

const VPC_PAGE: &str = "
    vpc_running AS (
        SELECT vpc_id,sum(running_pods) AS running_pods FROM (
            SELECT DISTINCT vpc_id,cluster,uid,vm,running_pods FROM linked_nodes
        ) nodes GROUP BY vpc_id
    ), rollup AS (
        SELECT i.vpc_id,i.vpc,i.project_id,i.region,
               count(i.subnet_id) FILTER (WHERE $2::text IS NULL OR s.port_count > 0) AS subnet_count,
               coalesce(sum(s.port_count),0) AS port_count,
               coalesce(sum(s.connected_ports),0) AS connected_ports,
               coalesce(sum(s.reserved_ports),0) AS reserved_ports,
               coalesce(sum(s.unverified_ports),0) AS unverified_ports,
               coalesce(sum(s.matching_ports),0) AS matching_ports,
               max(s.last_confirmed_at) AS last_confirmed_at,n.running_pods
        FROM inventory i LEFT JOIN stats s USING(subnet_id)
        LEFT JOIN vpc_running n ON n.vpc_id=i.vpc_id
        GROUP BY i.vpc_id,i.vpc,i.project_id,i.region,n.running_pods
    ), matching AS (
        SELECT * FROM rollup WHERE ($2::text IS NULL OR port_count > 0)
          AND ($6='' OR matching_ports > 0)
          AND ($7='' OR strpos(lower(concat_ws(' ',vpc,region,project_id)),lower($7)) > 0)
    ), page AS (
        SELECT * FROM matching ORDER BY region,vpc,vpc_id OFFSET $8 LIMIT $9
    )
    SELECT (SELECT count(*) FROM matching),
           (SELECT coalesce(jsonb_agg(page ORDER BY region,vpc,vpc_id),'[]') FROM page),
           (SELECT name FROM vmotter.network_regions WHERE id::text=$4),
           (SELECT name FROM vmotter.vpcs WHERE id=$5 AND ($4::text IS NULL OR region_id::text=$4)),
           (SELECT to_jsonb(max(last_confirmed_at)) FROM matching)
";

const SUBNET_PAGE: &str = "
    subnet_running AS (
        SELECT subnet_id,sum(running_pods) AS running_pods FROM linked_nodes GROUP BY subnet_id
    ), matching AS (
        SELECT i.*,coalesce(s.port_count,0) AS port_count,
               coalesce(s.connected_ports,0) AS connected_ports,
               coalesce(s.reserved_ports,0) AS reserved_ports,
               coalesce(s.unverified_ports,0) AS unverified_ports,s.last_confirmed_at,n.running_pods
        FROM inventory i LEFT JOIN stats s USING(subnet_id)
        LEFT JOIN subnet_running n ON n.subnet_id=i.subnet_id
        WHERE i.subnet_id IS NOT NULL AND ($2::text IS NULL OR s.port_count > 0)
          AND ($6='' OR s.matching_ports > 0)
          AND ($7='' OR strpos(lower(concat_ws(' ',subnet,zone,prefix)),lower($7)) > 0)
    ), page AS (
        SELECT * FROM matching ORDER BY subnet,zone,subnet_id OFFSET $8 LIMIT $9
    )
    SELECT (SELECT count(*) FROM matching),
           (SELECT coalesce(jsonb_agg(page ORDER BY subnet,zone,subnet_id),'[]') FROM page),
           (SELECT name FROM vmotter.network_regions WHERE id::text=$4),
           (SELECT name FROM vmotter.vpcs WHERE id=$5 AND ($4::text IS NULL OR region_id::text=$4)),
           (SELECT to_jsonb(max(last_confirmed_at)) FROM matching)
";

fn validate_page(search: &str, offset: i64, status: &str) -> Result<(), ApiError> {
    if search.len() > 253
        || !(0..=1_000_000).contains(&offset)
        || !matches!(
            status,
            "" | "connected"
                | "reserved"
                | "unknown"
                | "stale"
                | "inactive"
                | "missing"
                | "mismatch"
        )
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid network search, state, or page.",
        ));
    }
    Ok(())
}

fn network_scope(
    app: &App,
    region: Option<&str>,
    cluster: Option<&str>,
) -> Result<(Vec<String>, Value), ApiError> {
    super::admin_fleet::validate_region(region)?;
    let hosts = app.config.workers.keys().cloned().collect();
    let links = super::admin_fleet::cluster_vm_links(app, cluster)?;
    Ok((hosts, links))
}

fn network_page(
    search: Option<String>,
    offset: Option<i64>,
    status: Option<String>,
) -> Result<(String, i64, String), ApiError> {
    let search = search.unwrap_or_default();
    let offset = offset.unwrap_or_default();
    let status = status.unwrap_or_default();
    validate_page(&search, offset, &status)?;
    Ok((search, offset, status))
}

pub(super) async fn browse(
    State(app): State<App>,
    Path(level): Path<String>,
    Query(input): Query<Browse>,
) -> Result<Json<Value>, ApiError> {
    let page_sql = match level.as_str() {
        "vpcs" => VPC_PAGE,
        "subnets" if input.vpc.is_some() => SUBNET_PAGE,
        _ => return Err((StatusCode::BAD_REQUEST, "Select a VPC to view its subnets.")),
    };
    let (hosts, links) = network_scope(&app, input.region.as_deref(), input.cluster.as_deref())?;
    let (search, offset, status) = network_page(input.q, input.offset, input.status)?;
    tokio::task::spawn_blocking(move || -> Result<_> {
        let row = crate::storage::connect()?.query_one(
            &format!("{OBSERVED_PORTS}{NETWORK_PAGES}{page_sql}"),
            &[
                &hosts,
                &input.cluster,
                &links,
                &input.region,
                &input.vpc,
                &status,
                &search.trim(),
                &offset,
                &MONITOR_PAGE_SIZE,
            ],
        )?;
        let total: i64 = row.get(0);
        let rows: Value = row.get(1);
        Ok(Json(
            json!({"rows":rows,"total":total,"region_name":row.get::<_,Option<String>>(2),"vpc":row.get::<_,Option<String>>(3),
                   "last_confirmed_at":row.get::<_,Option<Value>>(4),"next_offset":(offset+MONITOR_PAGE_SIZE<total).then_some(offset+MONITOR_PAGE_SIZE),
                   "previous_offset":previous_offset(offset)}),
        ))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

#[derive(Deserialize)]
pub(super) struct PolicyScope {
    cluster: Option<String>,
    region: Option<String>,
    offset: Option<i64>,
}

pub(super) async fn policy(
    State(app): State<App>,
    Path(vpc): Path<Uuid>,
    Query(input): Query<PolicyScope>,
) -> Result<Json<Value>, ApiError> {
    super::admin_fleet::validate_region(input.region.as_deref())?;
    let hosts: Vec<_> = app.config.workers.keys().cloned().collect();
    let links = super::admin_fleet::cluster_vm_links(&app, input.cluster.as_deref())?;
    let offset = input.offset.unwrap_or_default();
    validate_page("", offset, "")?;
    let data = tokio::task::spawn_blocking(move || -> Result<_> {
        let row = crate::storage::connect()?.query_opt(
            &format!("{OBSERVED_PORTS}
            , selected AS (
                SELECT v.id,v.name,r.name AS region,v.project_id FROM vmotter.vpcs v
                JOIN vmotter.network_regions r ON r.id=v.region_id
                WHERE v.id=$5 AND ($4::text IS NULL OR r.id::text=$4)
                  AND ($2::text IS NULL OR EXISTS (SELECT 1 FROM scoped p WHERE p.vpc_id=v.id))
            ), matching AS (
                SELECT g.id AS group_id,g.name AS group_name,peer.name AS peer_name,
                       rule.direction,rule.protocol,rule.port
                FROM selected v JOIN vmotter.security_groups g ON g.vpc_id=v.id
                LEFT JOIN vmotter.security_group_rules rule ON rule.group_id=g.id
                LEFT JOIN vmotter.security_groups peer ON peer.id=rule.peer_id
            ), page AS (
                SELECT * FROM matching ORDER BY group_name,peer_name,direction,protocol,port OFFSET $6 LIMIT {MONITOR_PAGE_SIZE}
            )
            SELECT name,region,(SELECT count(*) FROM matching),
                 (SELECT coalesce(jsonb_agg(page ORDER BY group_name,peer_name,direction,protocol,port),'[]') FROM page),project_id
            FROM selected"),
            &[&hosts,&input.cluster,&links,&input.region,&vpc,&offset],
        )?;
        Ok(row.map(|row| {
            let total: i64 = row.get(2);
            json!({"vpc":row.get::<_,String>(0),"region_name":row.get::<_,String>(1),
                   "rows":row.get::<_,Value>(3),"project_id":row.get::<_,String>(4),"total":total,"next_offset":(offset+MONITOR_PAGE_SIZE<total).then_some(offset+MONITOR_PAGE_SIZE),
                   "previous_offset":previous_offset(offset)})
        }))
    }).await.map_err(internal)?.map_err(internal)?;
    data.map(Json)
        .ok_or((StatusCode::NOT_FOUND, "VPC not found in this scope."))
}

#[derive(Deserialize)]
pub(super) struct List {
    host: Option<Uuid>,
    vpc: Option<Uuid>,
    subnet: Option<Uuid>,
    port: Option<Uuid>,
    region: Option<String>,
    cluster: Option<String>,
    q: Option<String>,
    offset: Option<i64>,
    status: Option<String>,
}

pub(super) async fn list(
    State(app): State<App>,
    Query(input): Query<List>,
) -> Result<Json<Value>, ApiError> {
    let (hosts, links) = network_scope(&app, input.region.as_deref(), input.cluster.as_deref())?;
    let (search, offset, status) = network_page(input.q, input.offset, input.status)?;
    tokio::task::spawn_blocking(move || -> Result<_> {
        let row = crate::storage::connect()?.query_one(
            &format!("{OBSERVED_PORTS}, matching AS (
                SELECT * FROM scoped WHERE ($5='' OR strpos(lower(concat_ws(' ',vpc,subnet,address,mac,worker_name)),lower($5))>0)
                    AND ($7='' OR state=$7) AND ($8::uuid IS NULL OR vpc_id=$8)
                    AND ($9::uuid IS NULL OR subnet_id=$9) AND ($10::uuid IS NULL OR port_id=$10)
                    AND ($11::uuid IS NULL OR host_id=$11)
             ), page AS (
                SELECT matching.*, (SELECT coalesce(jsonb_agg(g.name ORDER BY g.name),'[]')
                  FROM vmotter.network_port_security_groups m JOIN vmotter.security_groups g ON g.id=m.group_id
                  WHERE m.port_id=matching.port_id) AS security_groups
                FROM matching ORDER BY region,vpc,subnet,address,port_id OFFSET $6 LIMIT {MONITOR_PAGE_SIZE}
             )
             SELECT (SELECT count(*) FROM matching),
               (SELECT COALESCE(jsonb_agg(page ORDER BY region,vpc,subnet,address,port_id),'[]') FROM page),
               (SELECT name FROM vmotter.network_regions WHERE id::text=$4),
               (SELECT name FROM vmotter.vpcs WHERE id=$8 AND ($4::text IS NULL OR region_id::text=$4)),
               (SELECT name FROM vmotter.subnets WHERE id=$9 AND ($8::uuid IS NULL OR vpc_id=$8)
                  AND ($4::text IS NULL OR region_id::text=$4)),
               (SELECT worker_name FROM vmotter.fleet_hosts WHERE id=$11),
               (SELECT to_jsonb(max(last_confirmed_at)) FROM matching)"),
            &[&hosts,&input.cluster,&links,&input.region,&search.trim(),&offset,&status,&input.vpc,&input.subnet,&input.port,&input.host],
        )?;
        let total: i64 = row.get(0);
        let rows: Value = row.get(1);
        ensure!(rows.is_array(), "invalid network evidence page");
        let region_name: Option<String> = row.get(2);
        Ok(Json(json!({"rows":rows,"total":total,"region_name":region_name,"vpc":row.get::<_,Option<String>>(3),
            "subnet":row.get::<_,Option<String>>(4),"host":row.get::<_,Option<String>>(5),
            "last_confirmed_at":row.get::<_,Option<Value>>(6),"next_offset":(offset+MONITOR_PAGE_SIZE<total).then_some(offset+MONITOR_PAGE_SIZE),
                   "previous_offset":previous_offset(offset)})))
    }).await.map_err(internal)?.map_err(internal)
}
