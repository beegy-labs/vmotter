use super::*;
use axum::Extension;
use postgres::error::SqlState;
use std::net::Ipv4Addr;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    name: String,
    project_id: String,
    zone_id: Uuid,
    machine_id: Uuid,
    management_address: Ipv4Addr,
    host_key_fingerprint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reservation {
    cluster_id: Uuid,
}

pub(super) async fn list() -> Result<Json<Vec<Value>>, ApiError> {
    task::spawn_blocking(|| -> Result<_, ApiError> {
        let rows = crate::storage::connect().map_err(internal)?.query(
            "SELECT jsonb_build_object('id',h.id,'name',h.name,'project_id',h.project_id,
                     'region',region.name,'zone',zone.name,'management_address',host(h.management_address),
                     'cluster_id',r.cluster_id,'cluster_name',c.name,
                     'preflight',CASE WHEN r.preflight_cluster_generation=c.generation
                          AND c.desired_state='present' THEN r.preflight_observation END,
                     'preflight_completed_at',CASE WHEN r.preflight_cluster_generation=c.generation
                          AND c.desired_state='present' THEN r.preflight_completed_at END,
                     'preflight_running',r.preflight_attempt IS NOT NULL
                         AND r.preflight_started_at > now()-interval '45 seconds')
             FROM vmotter.dedicated_compute_hosts h
             JOIN vmotter.network_zones zone ON zone.id=h.zone_id
             JOIN vmotter.network_regions region ON region.id=zone.region_id
             LEFT JOIN vmotter.dedicated_compute_reservations r ON r.host_id=h.id
             LEFT JOIN vmotter.vks_clusters c ON c.id=r.cluster_id
             ORDER BY region.name,zone.name,h.name,h.id", &[],
        ).map_err(internal)?;
        Ok(Json(rows.into_iter().map(|row| row.get(0)).collect()))
    }).await.map_err(internal)?
}

pub(super) async fn register(
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<Registration>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let fingerprint = input
        .host_key_fingerprint
        .strip_prefix("SHA256:")
        .unwrap_or_default();
    if !input.management_address.is_private()
        || input.machine_id.is_nil()
        || !input
            .name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
        || input.name.len() > 63
        || input.name.ends_with('-')
        || !input
            .name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        || fingerprint.len() != 43
        || !fingerprint
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provide a valid host name, private address, machine ID and SSH fingerprint.",
        ));
    }

    let actor = principal.map(|Extension(auth::Principal(id))| id);
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let actor = auth::audit_actor(&mut tx, actor).map_err(internal)?;
        let id: Uuid = tx.query_one(
            "INSERT INTO vmotter.dedicated_compute_hosts
             (name,project_id,zone_id,machine_id,management_address,host_key_fingerprint,registered_by)
             VALUES ($1,$2,$3,$4,$5::text::inet,$6,$7) RETURNING id",
            &[&input.name, &input.project_id, &input.zone_id, &input.machine_id,
              &input.management_address.to_string(), &input.host_key_fingerprint, &actor],
        ).map_err(|error| match error.code() {
            Some(&SqlState::UNIQUE_VIOLATION) => (StatusCode::CONFLICT, "Dedicated host identity already registered."),
            Some(&SqlState::FOREIGN_KEY_VIOLATION) => (StatusCode::BAD_REQUEST, "Select an existing project and zone."),
            _ => internal(error),
        })?.get(0);
        tx.commit().map_err(internal)?;
        Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
    }).await.map_err(internal)?
}

pub(super) async fn reserve(
    principal: Option<Extension<auth::Principal>>,
    Path(host): Path<Uuid>,
    Json(input): Json<Reservation>,
) -> Result<StatusCode, ApiError> {
    let actor = principal.map(|Extension(auth::Principal(id))| id);
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let actor = auth::audit_actor(&mut tx, actor).map_err(internal)?;
        let changed = tx
            .execute(
                "WITH candidate AS (
                SELECT c.id,c.project_id FROM vmotter.vks_clusters c
                JOIN vmotter.dedicated_compute_hosts h ON h.project_id=c.project_id
                WHERE h.id=$1 AND c.id=$2 AND c.kind='managed'
                  AND c.desired_state='present' AND c.observed_state='ready'
                FOR UPDATE OF c
             )
             INSERT INTO vmotter.dedicated_compute_reservations AS r
             (host_id, project_id, cluster_id, requested_by)
             SELECT $1,project_id,id,$3 FROM candidate
             ON CONFLICT (host_id) DO UPDATE SET cluster_id=excluded.cluster_id
             WHERE r.cluster_id=excluded.cluster_id",
                &[&host, &input.cluster_id, &actor],
            )
            .map_err(internal)?;
        if changed == 0 {
            return Err((
                StatusCode::CONFLICT,
                "Use an unreserved host and a ready managed cluster in the same project.",
            ));
        }
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(internal)?
}

pub(super) async fn release(
    Path((host, cluster)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    task::spawn_blocking(move || -> Result<_, ApiError> {
        crate::storage::connect().map_err(internal)?.execute(
            "DELETE FROM vmotter.dedicated_compute_reservations WHERE host_id=$1 AND cluster_id=$2",
            &[&host, &cluster],
        ).map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(internal)?
}

#[derive(Serialize)]
struct Preflight {
    dedicated_preflight: bool,
    attempt: Uuid,
    machine_id: Uuid,
    management_address: String,
    host_key_fingerprint: String,
    project_id: String,
    zone_id: Uuid,
    api_address: String,
    api_hostname: String,
    api_ca_fingerprint: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostObservation {
    attempt: Uuid,
    machine_id: Uuid,
    architecture: String,
    logical_cpus: u32,
    memory_bytes: u64,
    root_available_bytes: u64,
    kubernetes_config_present: bool,
    api_tls_reachable: bool,
}

pub(super) async fn preflight(
    State(app): State<App>,
    Path(host): Path<Uuid>,
    Json(input): Json<Reservation>,
) -> Result<StatusCode, ApiError> {
    let settings = app.config.managed_vks_executor.as_ref().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Managed VKS executor is unavailable.",
    ))?;
    let cluster = input.cluster_id;
    let attempt = Uuid::new_v4();
    let (work, generation) = task::spawn_blocking(move || -> Result<_, ApiError> {
        let row = crate::storage::connect().map_err(internal)?.query_opt(
            "UPDATE vmotter.dedicated_compute_reservations r
             SET preflight_attempt=$3,preflight_started_at=now(),
                 preflight_completed_at=NULL,preflight_observation=NULL,preflight_cluster_generation=NULL
             FROM vmotter.dedicated_compute_hosts h,vmotter.vks_clusters c,
                  vmotter.vks_control_plane_reservations cp,vmotter.vks_control_plane_hosts master
             WHERE cp.cluster_id=c.id AND master.id=cp.host_id AND master.state='eligible'
               AND c.api_hostname IS NOT NULL AND c.control_plane_ca_fingerprint IS NOT NULL
               AND r.host_id=$1 AND r.cluster_id=$2 AND h.id=r.host_id AND c.id=r.cluster_id
               AND c.desired_state='present' AND c.observed_state='ready'
               AND (r.preflight_attempt IS NULL OR r.preflight_started_at<now()-interval '45 seconds')
             RETURNING h.machine_id,host(h.management_address),h.host_key_fingerprint,h.project_id,
                       h.zone_id,c.generation,host(master.management_address),c.api_hostname,c.control_plane_ca_fingerprint",
            &[&host,&cluster,&attempt],
        ).map_err(internal)?.ok_or((StatusCode::CONFLICT, "A ready cluster reservation without a running preflight is required."))?;
        Ok((Preflight {
            dedicated_preflight: true,
            attempt,
            machine_id: row.get(0),
            management_address: row.get(1),
            host_key_fingerprint: row.get(2),
            project_id: row.get(3),
            zone_id: row.get(4),
            api_address: row.get(6),
            api_hostname: row.get(7),
            api_ca_fingerprint: row.get(8),
        }, row.get::<_,i64>(5)))
    }).await.map_err(internal)??;

    let observation = crate::vks::managed_execution::exchange_with_timeout::<_, HostObservation>(
        settings,
        &work,
        Duration::from_secs(30),
    )
    .await
    .ok()
    .filter(|result| {
        result.attempt == attempt
            && result.machine_id == work.machine_id
            && matches!(result.architecture.as_str(), "x86_64" | "aarch64")
            && result.logical_cpus > 0
            && result.memory_bytes > 0
    });
    let passed = observation.is_some();
    let observation = observation.map(|result| {
        serde_json::json!({
            "architecture":result.architecture, "logical_cpus":result.logical_cpus,
            "memory_bytes":result.memory_bytes, "root_available_bytes":result.root_available_bytes,
            "kubernetes_config_present":result.kubernetes_config_present,
        "api_tls_reachable":result.api_tls_reachable,
        })
    });
    let changed = task::spawn_blocking(move || -> Result<_, ApiError> {
        crate::storage::connect()
            .map_err(internal)?
            .execute(
                "UPDATE vmotter.dedicated_compute_reservations r
             SET preflight_attempt=NULL,preflight_completed_at=now(),preflight_observation=$4,
                 preflight_cluster_generation=$5
             FROM vmotter.vks_clusters c,vmotter.vks_control_plane_reservations cp,
                  vmotter.vks_control_plane_hosts master
             WHERE r.host_id=$1 AND r.cluster_id=$2 AND r.preflight_attempt=$3
               AND c.id=r.cluster_id AND c.generation=$5 AND c.desired_state='present'
               AND c.observed_state='ready' AND c.api_hostname=$6 AND c.control_plane_ca_fingerprint=$7
               AND cp.cluster_id=c.id AND master.id=cp.host_id AND master.state='eligible'
               AND host(master.management_address)=$8",
                &[&host, &cluster, &attempt, &observation, &generation,
                  &work.api_hostname, &work.api_ca_fingerprint, &work.api_address],
            )
            .map_err(internal)
    })
    .await
    .map_err(internal)??;
    if changed == 0 {
        return Err((
            StatusCode::CONFLICT,
            "The dedicated host reservation changed during preflight.",
        ));
    }
    if !passed {
        return Err((
            StatusCode::BAD_GATEWAY,
            "Dedicated host preflight failed. Check the controller inventory and SSH endpoint.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn reserves_only_once_and_only_within_the_project() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('dedicated-a','a'),('dedicated-b','b');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('dedicated-admin','test');
             INSERT INTO vmotter.network_regions(name) VALUES ('dedicated-region');
             INSERT INTO vmotter.network_zones(region_id,name)
             SELECT id,'dedicated-zone' FROM vmotter.network_regions WHERE name='dedicated-region';
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
             SELECT p.id,r.id,'vpc' FROM vmotter.projects p CROSS JOIN vmotter.network_regions r
             WHERE p.id IN ('dedicated-a','dedicated-b') AND r.name='dedicated-region';
             INSERT INTO vmotter.vks_clusters
                (kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state,observed_state)
             SELECT 'managed',n,v.project_id,u.id,v.region_id,v.id,'1.38.0','present','ready'
             FROM vmotter.vpcs v CROSS JOIN vmotter.users u CROSS JOIN (VALUES ('game'),('other')) names(n)
             WHERE v.project_id IN ('dedicated-a','dedicated-b') AND u.username='dedicated-admin';",
        )?;
        let actor: Uuid = db
            .query_one(
                "SELECT id FROM vmotter.users WHERE username='dedicated-admin'",
                &[],
            )?
            .get(0);
        let zone_id = db
            .query_one(
                "SELECT id FROM vmotter.network_zones WHERE name='dedicated-zone'",
                &[],
            )?
            .get(0);
        let cluster = |db: &mut postgres::Client, project: &str, name: &str| -> Result<Uuid> {
            Ok(db
                .query_one(
                    "SELECT id FROM vmotter.vks_clusters WHERE project_id=$1 AND name=$2",
                    &[&project, &name],
                )?
                .get(0))
        };
        let game = cluster(&mut db, "dedicated-a", "game")?;
        let other = cluster(&mut db, "dedicated-a", "other")?;
        let unrelated = cluster(&mut db, "dedicated-b", "game")?;
        let runtime = tokio::runtime::Runtime::new()?;
        let principal = || Some(Extension(auth::Principal(actor)));
        let (_, Json(registered)) = runtime
            .block_on(register(
                principal(),
                Json(Registration {
                    name: "test-host".into(),
                    project_id: "dedicated-a".into(),
                    zone_id,
                    machine_id: Uuid::new_v4(),
                    management_address: "10.12.34.56".parse()?,
                    host_key_fingerprint: format!("SHA256:{}", "a".repeat(43)),
                }),
            ))
            .unwrap();
        let host = serde_json::from_value(registered["id"].clone())?;
        let request = |cluster_id| {
            runtime.block_on(reserve(
                principal(),
                Path(host),
                Json(Reservation { cluster_id }),
            ))
        };
        assert_eq!(request(unrelated).unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(request(game), Ok(StatusCode::NO_CONTENT));
        assert_eq!(request(game), Ok(StatusCode::NO_CONTENT));
        assert_eq!(request(other).unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(
            runtime.block_on(release(Path((host, unrelated)))),
            Ok(StatusCode::NO_CONTENT)
        );
        let Json(hosts) = runtime.block_on(list()).unwrap();
        assert_eq!(hosts[0]["cluster_id"], game.to_string());
        assert_eq!(
            runtime.block_on(release(Path((host, game)))),
            Ok(StatusCode::NO_CONTENT)
        );
        assert_eq!(request(other), Ok(StatusCode::NO_CONTENT));
        Ok(())
    }
}
