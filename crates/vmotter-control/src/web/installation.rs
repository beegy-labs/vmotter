use super::{ApiError, App, MONITOR_PAGE_SIZE};
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

mod evidence;
mod paths;

const ROLES: [&str; 3] = ["controller", "edge", "compute"];
const STATES: [&str; 5] = ["failed", "stale", "unverified", "collecting", "current"];

#[derive(Clone, Default, Deserialize)]
pub(super) struct Scope {
    region: Option<String>,
    zone: Option<String>,
    site: Option<String>,
    role: Option<String>,
    state: Option<String>,
    q: Option<String>,
    #[serde(default)]
    offset: usize,
}

impl Scope {
    fn validate(&self) -> Result<(), ApiError> {
        if [&self.region, &self.zone, &self.site]
            .into_iter()
            .flatten()
            .any(|value| value != "unassigned" && Uuid::parse_str(value).is_err())
            || self
                .role
                .as_deref()
                .is_some_and(|role| !ROLES.contains(&role))
            || self
                .state
                .as_deref()
                .is_some_and(|state| !STATES.contains(&state))
            || self
                .q
                .as_ref()
                .is_some_and(|text| text.trim().chars().count() > 100)
        {
            return Err((StatusCode::BAD_REQUEST, "Invalid installation filter."));
        }
        Ok(())
    }

    fn includes(&self, server: &Value) -> bool {
        [
            ("region_id", &self.region),
            ("zone_id", &self.zone),
            ("site_id", &self.site),
        ]
        .into_iter()
        .all(|(key, filter)| {
            filter
                .as_deref()
                .is_none_or(|filter| match server[key].as_str() {
                    Some(id) => {
                        Uuid::parse_str(id).ok() == Uuid::parse_str(filter).ok()
                            && filter != "unassigned"
                    }
                    None => filter == "unassigned",
                })
        })
    }

    fn unscoped(&self) -> bool {
        self.region.is_none() && self.zone.is_none() && self.site.is_none()
    }
}

fn page(rows: Vec<Value>, offset: usize) -> (Vec<Value>, Option<usize>, Option<usize>) {
    let size = MONITOR_PAGE_SIZE as usize;
    let total = rows.len();
    let last = total.saturating_sub(1) / size * size;
    let previous = (offset > 0).then_some(offset.saturating_sub(size).min(last));
    let next = offset.saturating_add(size);
    (
        rows.into_iter().skip(offset).take(size).collect(),
        previous,
        (next < total).then_some(next),
    )
}

fn inventory(db: &mut postgres::Client) -> anyhow::Result<(Uuid, Vec<Value>)> {
    let mut tx = db
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    let id = tx
        .query_one(
            "SELECT id FROM vmotter.fleet_installation WHERE singleton",
            &[],
        )?
        .get(0);
    let query = format!(
        "SELECT to_jsonb(machine) FROM ({}) machine",
        include_str!(concat!(env!("OUT_DIR"), "/installation_inventory.sql"))
    );
    let servers = tx
        .query(&query, &[])?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    tx.commit()?;
    Ok((id, servers))
}

pub(super) async fn overview(
    State(app): State<App>,
    Query(scope): Query<Scope>,
) -> Result<([(&'static str, &'static str); 1], Json<Value>), ApiError> {
    scope.validate()?;
    let result = tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::connect()?;
        let (id, servers) = inventory(&mut db)?;
        let evidence = evidence::read(&mut db, &app).unwrap_or_else(|error| {
            eprintln!("Installation observations unavailable: {error:#}");
            BTreeMap::new()
        });
        Ok::<_, anyhow::Error>(project(&app, id, &servers, &evidence, &scope))
    })
    .await
    .map_err(super::internal)?
    .map_err(unavailable)?;
    Ok(([("cache-control", "no-store")], Json(result)))
}

fn unavailable(error: anyhow::Error) -> ApiError {
    eprintln!("Installation inventory unavailable: {error:#}");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Installation inventory unavailable.",
    )
}

fn has_role(server: &Value, role: &str) -> bool {
    server["roles"]
        .as_array()
        .is_some_and(|roles| roles.iter().any(|item| item == role))
}

fn project(
    app: &App,
    id: Uuid,
    servers: &[Value],
    evidence: &evidence::Observations,
    scope: &Scope,
) -> Value {
    let now = crate::clock::epoch_seconds_or_zero();
    let hosts = app.fleet.host_states();
    let mut locations = BTreeMap::new();
    let mut counts = ROLES.map(|_| [0usize; 5]);
    let mut verified = [0usize; 3];
    let mut server_count = 0;
    let mut rows = Vec::new();
    let mut mapped = BTreeSet::new();
    let search = scope.q.as_deref().unwrap_or("").trim().to_lowercase();
    for server in servers {
        let worker = server["worker_name"].as_str();
        mapped.extend(worker);
        locations.entry((server["region_id"].to_string(), server["zone_id"].to_string(), server["site_id"].to_string()))
            .or_insert_with(|| json!({
                "region_id": server["region_id"], "region": server["region"], "zone_id": server["zone_id"],
                "zone": server["zone"], "site_id": server["site_id"], "site": server["site"]
            }));
        if !scope.includes(server) {
            continue;
        }
        server_count += usize::from(ROLES.iter().any(|role| has_role(server, role)));
        for (index, role) in ROLES
            .into_iter()
            .enumerate()
            .filter(|(_, role)| has_role(server, role))
        {
            let observation = evidence.get(&(
                server["id"].as_str().unwrap_or_default().to_owned(),
                role.to_owned(),
            ));
            let worker = (role == "compute").then_some(worker).flatten();
            let configured = worker.is_some_and(|name| app.config.workers.contains_key(name));
            let local = worker
                .filter(|_| configured)
                .and_then(|name| hosts.get(name));
            let (state, success, failure, verification) = if let Some(obs) = observation {
                (obs.state(now, role), obs.success, obs.failure, obs.verified)
            } else if let Some(&(state, success)) = local.filter(|_| {
                worker.is_none_or(|name| !app.installation_bindings.compute.contains_key(name))
            }) {
                (state, success, None, success)
            } else {
                (
                    if configured {
                        "collecting"
                    } else {
                        "unverified"
                    },
                    None,
                    None,
                    None,
                )
            };
            let rank = STATES
                .iter()
                .position(|value| *value == state)
                .expect("installation state");
            counts[index][rank] += 1;
            verified[index] += usize::from(verification.is_some());
            let name = server["name"].as_str().unwrap_or_default();
            if scope.role.as_deref().is_some_and(|value| value != role)
                || scope.state.as_deref().is_some_and(|value| value != state)
                || !name.to_lowercase().contains(&search)
            {
                continue;
            }
            rows.push((rank, name, json!({
                "server_id":server["id"], "name":name, "role":role, "region_id":server["region_id"],
                "zone_id":server["zone_id"], "site_id":server["site_id"],
                "worker_id":worker.map(|_| &server["worker_id"]),
                "installed_at":worker.and_then(|_| server["installed_at"].as_u64()),
                "version":observation.and_then(|obs| obs.version.as_deref())
                    .or_else(|| worker.and_then(|_| server["version"].as_str())),
                "verified_at":verification, "state":state, "last_success_at":success,
                "last_failure_at":failure, "reason":(role == "compute" && !configured).then_some("not_configured"),
                "policy_state":observation.and_then(|obs| obs.policy_state.as_deref()),
            })));
        }
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(b.1))
            .then_with(|| a.2["server_id"].as_str().cmp(&b.2["server_id"].as_str()))
            .then_with(|| a.2["role"].as_str().cmp(&b.2["role"].as_str()))
    });
    let roles: Vec<_> = ROLES
        .into_iter()
        .enumerate()
        .map(|(index, role)| {
            let registered: usize = counts[index].iter().sum();
            let states: BTreeMap<_, _> = STATES.into_iter().zip(counts[index]).collect();
            json!({"role":role,"registered":registered,"verified":verified[index],
            "unknown":registered-verified[index],"responding":states["current"],"states":states})
        })
        .collect();
    let total = rows.len();
    let (rows, previous_offset, next_offset) =
        page(rows.into_iter().map(|row| row.2).collect(), scope.offset);
    json!({"installation_id":id,"as_of":now,"locations":locations.into_values().collect::<Vec<_>>(),
        "server_count":server_count,"unmapped_compute_count":scope.unscoped().then(||
            app.config.workers.keys().filter(|name| !mapped.contains(name.as_str())).count()),
        "roles":roles,"rows":rows,"total":total,"previous_offset":previous_offset,"next_offset":next_offset})
}

pub(super) use evidence::{Binding, Bindings, master_loop, record_compute, record_edge};
pub(super) use paths::flows;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_scope_matches_location_ids_and_unassigned() {
        let id = Uuid::new_v4();
        let server = json!({"region_id":id,"site_id":null});
        let mut scope = Scope {
            region: Some(id.to_string().to_uppercase()),
            site: Some("unassigned".into()),
            ..Scope::default()
        };
        assert!(scope.validate().is_ok());
        assert!(scope.includes(&server));
        scope.site = Some(Uuid::new_v4().to_string());
        assert!(!scope.includes(&server));
        scope.role = Some("worker".into());
        assert!(scope.validate().is_err());
    }

    #[test]
    fn installation_pages_recover_from_expired_offsets() {
        let rows: Vec<_> = (0..400).map(|i| json!(i)).collect();
        let (last, previous, next) = page(rows.clone(), 375);
        assert_eq!(last.len(), 25);
        assert_eq!(previous, Some(350));
        assert_eq!(next, None);
        let (missing, previous, next) = page(rows, usize::MAX);
        assert!(missing.is_empty());
        assert_eq!(previous, Some(375));
        assert_eq!(next, None);
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn installation_inventory_reads_colocated_roles_and_empty_locations() -> anyhow::Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let id = Uuid::new_v4();
        let zone = db
            .query_one(
                "INSERT INTO vmotter.network_regions(name) VALUES ('install-test') RETURNING id",
                &[],
            )?
            .get::<_, Uuid>(0);
        let zone = db
            .query_one(
                "INSERT INTO vmotter.network_zones(region_id,name) VALUES ($1,'a') RETURNING id",
                &[&zone],
            )?
            .get::<_, Uuid>(0);
        let site = db
            .query_one(
                "INSERT INTO vmotter.fleet_sites(zone_id,name) VALUES ($1,'home') RETURNING id",
                &[&zone],
            )?
            .get::<_, Uuid>(0);
        db.execute("INSERT INTO vmotter.physical_servers(id,name,site_id,roles) VALUES ($1,'shared',$2,ARRAY['controller','edge'])", &[&id,&site])?;
        let (_, servers) = inventory(&mut db)?;
        assert_eq!(servers.len(), 1);
        assert!(has_role(&servers[0], "controller"));
        assert!(has_role(&servers[0], "edge"));
        assert!(!has_role(&servers[0], "compute"));
        assert_eq!(servers[0]["site_id"], site.to_string());
        assert!(servers[0]["worker_id"].is_null());
        Ok(())
    }
}
