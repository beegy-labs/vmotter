use super::{MONITOR_PAGE_SIZE, previous_offset};
use super::{ApiError, App, Config, internal};
use anyhow::Result;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use postgres::error::SqlState;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn sync_configured(config: &Config) -> Result<()> {
    let names: Vec<_> = config.workers.keys().cloned().collect();
    crate::storage::connect()?.execute(
        "WITH added AS (
            INSERT INTO vmotter.fleet_hosts (worker_name)
            SELECT unnest($1::text[]) ON CONFLICT (worker_name) DO NOTHING
            RETURNING id, worker_name
         )
         INSERT INTO vmotter.fleet_host_events (host_id, actor, source, action, details)
         SELECT id, 'controller', 'configuration', 'registered',
                jsonb_build_object('worker_name', worker_name) FROM added",
        &[&names],
    )?;
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct List {
    status: Option<String>,
    region: Option<String>,
    q: Option<String>,
    offset: Option<i64>,
}

fn query(search: Option<&str>, offset: Option<i64>) -> Result<(&str, i64), ApiError> {
    let search = search.unwrap_or_default().trim();
    let offset = offset.unwrap_or_default();
    if search.len() > 253 || !(0..=1_000_000).contains(&offset) {
        return Err((StatusCode::BAD_REQUEST, "Invalid fleet search or page."));
    }
    Ok((search, offset))
}

pub(super) async fn hosts(
    State(app): State<App>,
    Query(input): Query<List>,
) -> Result<Json<Value>, ApiError> {
    query(input.q.as_deref(), input.offset)?;
    super::admin_fleet::validate_region(input.region.as_deref())?;
    let status = input.status.as_deref().unwrap_or_default();
    if !matches!(status, "" | "current" | "failed" | "stale" | "collecting") {
        return Err((StatusCode::BAD_REQUEST, "Invalid host observation state."));
    }
    let configured: Vec<_> = app.config.workers.keys().cloned().collect();
    let states = app.fleet.host_states();
    let matching = (!status.is_empty()).then(|| {
        configured
            .iter()
            .filter(|name| states.get(*name).map_or("collecting", |value| value.0) == status)
            .cloned()
            .collect::<Vec<_>>()
    });
    let Json(mut result) = blocking(move || {
        let (search, offset) = query(input.q.as_deref(), input.offset).expect("validated query");
        let row = crate::storage::connect()?.query_one(
            "WITH matching AS (
                 SELECT h.id, h.worker_name, h.install_source, h.worker_name = ANY($3::text[]) AS configured,
                        s.name AS site, z.name AS zone, r.name AS region
                 FROM vmotter.fleet_hosts h
                 LEFT JOIN vmotter.fleet_sites s ON s.id = h.site_id
                 LEFT JOIN vmotter.network_zones z ON z.id = s.zone_id
                 LEFT JOIN vmotter.network_regions r ON r.id = z.region_id
                 WHERE ($1 = '' OR strpos(lower(concat_ws(' ', h.worker_name, s.name, z.name, r.name)), lower($1)) > 0)
                   AND ($4::text IS NULL OR coalesce(r.id::text,'unassigned')=$4)
                   AND ($5::text[] IS NULL OR h.worker_name=ANY($5))
             ), page AS (SELECT * FROM matching ORDER BY worker_name OFFSET $2 LIMIT $6)
             SELECT (SELECT count(*) FROM matching),
                    COALESCE((SELECT jsonb_agg(page ORDER BY worker_name) FROM page), '[]'),
                    (SELECT name FROM vmotter.network_regions WHERE id::text=$4)",
            &[&search, &offset, &configured, &input.region, &matching, &MONITOR_PAGE_SIZE],
        )?;
        let total: i64 = row.get(0);
        let rows: Value = row.get(1);
        let region_name: Option<String> = row.get(2);
        let next = offset + MONITOR_PAGE_SIZE;
        Ok(json!({"rows": rows, "total": total, "region_name": region_name, "next_offset": (next < total).then_some(next), "previous_offset": previous_offset(offset)}))
    }).await?;
    if let Some(rows) = result["rows"].as_array_mut() {
        for row in rows {
            if row["configured"] == true
                && let Some(name) = row["worker_name"].as_str()
            {
                row["observation"] = app.fleet.host_observation(name, false);
            }
        }
    }
    Ok(Json(result))
}

pub(super) async fn host(
    State(app): State<App>,
    Extension(role): Extension<crate::auth::Role>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let configured: Vec<_> = app.config.workers.keys().cloned().collect();
    let Json(mut value) = blocking(move || {
        Ok(crate::storage::connect()?.query_opt(
            "SELECT to_jsonb(h) || jsonb_build_object(
                 'installation_id', i.id, 'site', s.name, 'zone', z.name, 'region', r.name,
                 'configured', h.worker_name = ANY($2::text[]),
                 'management_source', CASE WHEN h.worker_name = ANY($2::text[]) THEN 'configuration' END,
                 'registration_revision', coalesce((SELECT max(id) FROM vmotter.fleet_host_events WHERE host_id=h.id),0),
                 'events', (SELECT COALESCE(jsonb_agg(x ORDER BY id DESC), '[]') FROM (
                     SELECT * FROM vmotter.fleet_host_events WHERE host_id = h.id ORDER BY id DESC LIMIT 25
                 ) x)
             )
             FROM vmotter.fleet_hosts h CROSS JOIN vmotter.fleet_installation i
             LEFT JOIN vmotter.fleet_sites s ON s.id = h.site_id
             LEFT JOIN vmotter.network_zones z ON z.id = s.zone_id
             LEFT JOIN vmotter.network_regions r ON r.id = z.region_id
             WHERE h.id = $1",
            &[&id, &configured],
        )?.map_or(Value::Null, |row| row.get(0)))
    }).await?;
    if value.is_null() {
        return Err((StatusCode::NOT_FOUND, "Host registration not found."));
    }
    if value["configured"] == true
        && let Some(name) = value["worker_name"].as_str()
    {
        value["observation"] = app.fleet.host_observation(name, true);
        value["configuration_loaded_at"] = json!(app.config_loaded_at);
        if role == crate::auth::Role::Admin {
            value["configuration_path"] = json!(app.config_path.to_string_lossy());
        }
    }
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct InstancePage {
    offset: Option<i64>,
}

pub(super) async fn host_instances(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Query(input): Query<InstancePage>,
) -> Result<Json<Value>, ApiError> {
    let (_, offset) = query(None, input.offset)?;
    let configured: Vec<_> = app.config.workers.keys().cloned().collect();
    let links = super::admin_fleet::cluster_vm_links(&app, None)?;
    let Json(value) = blocking(move || {
        let ports = super::network_evidence::OBSERVED_PORTS;
        let row = crate::storage::connect()?.query_one(
            &format!("{ports}, matching AS (
                 SELECT j.id,j.name,j.image,j.result->>'id' AS vm_id,j.worker_node_uid
                 FROM vmotter.jobs j JOIN vmotter.fleet_hosts h ON h.worker_name=j.host
                 WHERE h.id=$5 AND j.status='succeeded' AND j.deletion_state IS NULL
                   AND j.result->>'id' IS NOT NULL
             ), page AS (
                 SELECT * FROM matching ORDER BY name,id OFFSET $6 LIMIT {MONITOR_PAGE_SIZE}
             ), port_totals AS (
                 SELECT p.vm_id::text AS vm_id, count(*) FILTER (WHERE p.state='connected') AS connected,
                        count(*) AS registered
                 FROM scoped p JOIN (SELECT DISTINCT vm_id FROM page) v ON v.vm_id=p.vm_id::text
                 WHERE p.host_id=$5
                 GROUP BY p.vm_id
             ), details AS (
                 SELECT page.id,page.name,page.image,page.vm_id,
                        (SELECT coalesce(jsonb_agg(jsonb_build_object('cluster',k.cluster,'name',k.name)
                                  ORDER BY k.cluster,k.name),'[]') FROM
                           jsonb_to_recordset($3::jsonb) AS k(cluster text,uid text,vm text,name text)
                           WHERE k.uid=page.worker_node_uid AND k.vm=page.vm_id) AS nodes,
                        coalesce(port_totals.connected,0) AS connected_ports,
                        coalesce(port_totals.registered,0) AS registered_ports
                 FROM page LEFT JOIN port_totals ON port_totals.vm_id=page.vm_id
             )
             SELECT EXISTS(SELECT FROM vmotter.fleet_hosts WHERE id=$5),
                    (SELECT count(*) FROM matching),
                    (SELECT coalesce(jsonb_agg(details ORDER BY name,id),'[]') FROM details)"),
            &[&configured,&Option::<String>::None,&links,&Option::<String>::None,&id,&offset],
        )?;
        if !row.get::<_, bool>(0) {
            return Ok(Value::Null);
        }
        let total: i64 = row.get(1);
        let rows: Value = row.get(2);
        let next = offset + MONITOR_PAGE_SIZE;
        Ok(json!({"rows":rows,"total":total,"next_offset":(next < total).then_some(next),"previous_offset":previous_offset(offset)}))
    }).await?;
    if value.is_null() {
        return Err((StatusCode::NOT_FOUND, "Host registration not found."));
    }
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct EventQuery {
    region: Option<String>,
    q: Option<String>,
    offset: Option<i64>,
    anchor: Option<i64>,
    event: Option<i64>,
    #[serde(default)]
    recent: bool,
}

pub(super) async fn events(Query(input): Query<EventQuery>) -> Result<Json<Value>, ApiError> {
    let (_, offset) = query(input.q.as_deref(), input.offset)?;
    super::admin_fleet::validate_region(input.region.as_deref())?;
    if input.anchor.is_some_and(|value| value < 0)
        || input.event.is_some_and(|value| value <= 0)
        || input.recent && (offset != 0 || input.anchor.is_some() || input.event.is_some())
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid event page."));
    }
    blocking(move || {
        let (search, offset) = query(input.q.as_deref(), input.offset).expect("validated query");
        let row = crate::storage::connect()?.query_one(
            "WITH boundary AS (
                 SELECT coalesce($4::bigint,(SELECT max(id) FROM vmotter.fleet_host_events),0) AS anchor
             ), matching AS NOT MATERIALIZED (
                 SELECT e.id,e.host_id,e.actor,e.source,e.action,e.recorded_at,e.details,h.worker_name,
                        coalesce(e.details #>> '{location,region_id}',r.id::text) AS region_id,
                        coalesce(e.details #>> '{location,region}',r.name) AS region,
                        coalesce(e.details #>> '{location,zone}',z.name) AS zone,
                        coalesce(e.details #>> '{location,site}',s.name) AS site,
                        'applied' AS result
                 FROM vmotter.fleet_host_events e JOIN vmotter.fleet_hosts h ON h.id=e.host_id
                 LEFT JOIN vmotter.fleet_sites s ON NOT (e.details ? 'location') AND s.id::text=e.details->>'site_id'
                 LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
                 LEFT JOIN vmotter.network_regions r ON r.id=z.region_id
                 WHERE e.id <= (SELECT anchor FROM boundary) AND ($6::bigint IS NULL OR e.id=$6)
                   AND ($3::text IS NULL OR coalesce(e.details #>> '{location,region_id}',r.id::text,'unassigned')=$3)
                   AND ($1='' OR strpos(lower(concat_ws(' ', e.actor,e.source,e.action,h.worker_name,
                       coalesce(e.details #>> '{location,site}',s.name),
                       coalesce(e.details #>> '{location,zone}',z.name),
                       coalesce(e.details #>> '{location,region}',r.name))),lower($1))>0)
             ), page AS (
                 SELECT * FROM matching ORDER BY id DESC OFFSET $2 LIMIT CASE WHEN $5::boolean THEN 5 ELSE $7::bigint END
             )
             SELECT CASE WHEN $5::boolean THEN NULL ELSE (SELECT count(*) FROM matching) END,
                    coalesce((SELECT jsonb_agg(page ORDER BY id DESC) FROM page),'[]'),
                    (SELECT name FROM vmotter.network_regions WHERE id::text=$3),
                    (SELECT anchor FROM boundary)",
            &[&search,&offset,&input.region,&input.anchor,&input.recent,&input.event,&MONITOR_PAGE_SIZE],
        )?;
        let total: Option<i64> = row.get(0);
        let rows: Value = row.get(1);
        let region_name: Option<String> = row.get(2);
        let anchor: i64 = row.get(3);
        Ok(json!({"rows":rows,"total":total,"region_name":region_name,"anchor":anchor,
            "next_offset":total.filter(|total| offset+MONITOR_PAGE_SIZE<*total).map(|_| offset+MONITOR_PAGE_SIZE),
            "previous_offset":previous_offset(offset)}))
    }).await
}

pub(super) async fn locations() -> Result<Json<Value>, ApiError> {
    blocking(|| {
        Ok(crate::storage::connect()?.query_one(
            "SELECT jsonb_build_object(
                 'zones', (SELECT COALESCE(jsonb_agg(z ORDER BY z.region, z.name), '[]') FROM (
                     SELECT z.id, z.name, r.name AS region FROM vmotter.network_zones z
                     JOIN vmotter.network_regions r ON r.id = z.region_id
                 ) z),
                 'sites', (SELECT COALESCE(jsonb_agg(s ORDER BY s.region, s.zone, s.name), '[]') FROM (
                     SELECT s.*, z.name AS zone, r.name AS region FROM vmotter.fleet_sites s
                     JOIN vmotter.network_zones z ON z.id = s.zone_id
                     JOIN vmotter.network_regions r ON r.id = z.region_id
                 ) s)
             )", &[])?.get(0))
    }).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Site {
    name: String,
    zone_id: Uuid,
}

pub(super) async fn register_site(
    Json(site): Json<Site>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let name = site.name.trim().to_owned();
    if name.is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "Enter a valid site name."));
    }
    blocking(move || {
        let row = crate::storage::connect()?.query_one(
            "INSERT INTO vmotter.fleet_sites (zone_id, name) VALUES ($1, $2) RETURNING id",
            &[&site.zone_id, &name],
        )?;
        let id: Uuid = row.get(0);
        Ok(json!({"id": id}))
    })
    .await
    .map(|site| (StatusCode::CREATED, site))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostUpdate {
    if_revision: Option<i64>,
    site_id: Option<Uuid>,
    install_source: String,
    installed_at: Option<String>,
    deployment_run: Option<String>,
    version: Option<String>,
}

enum HostUpdateOutcome {
    Saved,
    Missing,
    Changed,
}

pub(super) async fn update_host(
    Path(id): Path<Uuid>,
    Json(input): Json<HostUpdate>,
) -> Result<StatusCode, ApiError> {
    if input.if_revision.is_some_and(|revision| revision < 0)
        || !matches!(
            input.install_source.as_str(),
            "unknown" | "manual" | "cli" | "ansible"
        )
        || [&input.installed_at, &input.deployment_run, &input.version]
            .into_iter()
            .flatten()
            .any(|value| value.len() > 128 || value.chars().any(char::is_control))
        || input
            .installed_at
            .as_deref()
            .is_some_and(|time| !time.ends_with('Z') || !time.contains('T'))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid installation metadata. Use UTC for the installation time.",
        ));
    }
    let Json(outcome) = blocking(move || {
        let mut client = crate::storage::connect()?;
        let mut tx = client.transaction()?;
        let previous = tx.query_opt(
            "SELECT to_jsonb(h) FROM vmotter.fleet_hosts h WHERE id = $1 FOR UPDATE", &[&id]
        )?.map(|row| row.get::<_,Value>(0));
        let Some(previous) = previous else {
            return Ok(HostUpdateOutcome::Missing);
        };
        if let Some(expected) = input.if_revision {
            let actual: i64 = tx.query_one(
                "SELECT coalesce(max(id),0) FROM vmotter.fleet_host_events WHERE host_id=$1",
                &[&id],
            )?.get(0);
            if expected != actual {
                return Ok(HostUpdateOutcome::Changed);
            }
        }
        tx.execute(
                "WITH changed AS (
                     UPDATE vmotter.fleet_hosts h SET site_id=$2, install_source=$3,
                         installed_at=$4::text::timestamptz, deployment_run=$5, version=$6
                     WHERE id=$1 AND (site_id, install_source, installed_at, deployment_run, version)
                         IS DISTINCT FROM ($2, $3, $4::text::timestamptz, $5, $6)
                     RETURNING h.*
                 ), locations AS (
                     SELECT s.id, jsonb_build_object('site',s.name,'zone',z.name,'region',r.name,'region_id',r.id) AS location
                     FROM vmotter.fleet_sites s JOIN vmotter.network_zones z ON z.id=s.zone_id
                     JOIN vmotter.network_regions r ON r.id=z.region_id
                     WHERE s.id IN ($2,($7::jsonb->>'site_id')::uuid)
                 )
                 INSERT INTO vmotter.fleet_host_events (host_id, actor, source, action, details)
                 SELECT c.id, 'admin', 'dashboard', 'updated', to_jsonb(c) ||
                        jsonb_build_object('previous',$7::jsonb,'location',new.location,'previous_location',old.location)
                 FROM changed c LEFT JOIN locations new ON new.id=c.site_id
                 LEFT JOIN locations old ON old.id=($7::jsonb->>'site_id')::uuid",
                &[&id, &input.site_id, &input.install_source, &input.installed_at, &input.deployment_run, &input.version, &previous],
        )?;
        tx.commit()?;
        Ok(HostUpdateOutcome::Saved)
    }).await?;
    match outcome {
        HostUpdateOutcome::Saved => Ok(StatusCode::NO_CONTENT),
        HostUpdateOutcome::Changed => Err((
            StatusCode::CONFLICT,
            "Host registration changed. Reload it before saving.",
        )),
        HostUpdateOutcome::Missing => Err((StatusCode::NOT_FOUND, "Host registration not found.")),
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<Json<T>, ApiError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(|error| {
            match error
                .downcast_ref::<postgres::Error>()
                .and_then(postgres::Error::code)
            {
                Some(&SqlState::UNIQUE_VIOLATION) => (
                    StatusCode::CONFLICT,
                    "This site already exists in the selected zone.",
                ),
                Some(&SqlState::FOREIGN_KEY_VIOLATION) => {
                    (StatusCode::BAD_REQUEST, "Select an existing site or zone.")
                }
                Some(&SqlState::INVALID_DATETIME_FORMAT | &SqlState::DATETIME_FIELD_OVERFLOW) => (
                    StatusCode::BAD_REQUEST,
                    "Enter a valid UTC installation date and time.",
                ),
                _ => internal(error),
            }
        })
}
