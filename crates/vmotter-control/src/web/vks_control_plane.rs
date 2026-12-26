use super::*;
use axum::Extension;
use postgres::error::SqlState;
use serde_json::json;
use std::net::Ipv4Addr;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostRegistration {
    machine_id: Uuid,
    management_address: Ipv4Addr,
    host_key_fingerprint: String,
    region_id: Uuid,
    zone_id: Uuid,
    kubernetes_version: String,
    internal_vm_job_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostReview {
    revision: i64,
    eligible: bool,
    reference: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostReturn {
    revision: i64,
    operation_id: Uuid,
    machine_id: Uuid,
    host_key_fingerprint: String,
    reference: String,
}

pub(super) async fn list_hosts() -> Result<Json<Vec<Value>>, ApiError> {
    task::spawn_blocking(|| -> anyhow::Result<_> {
        let rows = crate::storage::connect()?.query(
            "SELECT to_jsonb(h) || jsonb_build_object(
                'management_address',host(h.management_address),
                'region',region.name,'zone',zone.name,'cluster_id',r.cluster_id,
                'return_operation_id',CASE WHEN internal.job_id IS NULL THEN ready.operation_id END,
                'internal_vm_job_id',internal.job_id,'internal_vm_retired',internal.retired_at IS NOT NULL,
                'verification_current',coalesce(h.verified_at>now()-interval '24 hours',false))
             FROM vmotter.vks_control_plane_hosts h
             JOIN vmotter.network_regions region ON region.id=h.region_id
             JOIN vmotter.network_zones zone ON zone.id=h.zone_id
             LEFT JOIN vmotter.vks_control_plane_reservations r ON r.host_id=h.id
             LEFT JOIN vmotter.vks_returnable_master_hosts ready ON ready.host_id=h.id
             LEFT JOIN vmotter.vks_internal_master_vms internal ON internal.host_id=h.id
             ORDER BY region.name,zone.name,h.id",
            &[],
        )?;
        Ok(Json(rows.into_iter().map(|row| row.get(0)).collect()))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

pub(super) async fn return_host(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<HostReturn>,
) -> Result<Json<Value>, ApiError> {
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "VKS host verification is unavailable.");
    let conflict = (StatusCode::CONFLICT, "VKS host return is stale or incomplete.");
    let Some(key) = input.host_key_fingerprint.strip_prefix("SHA256:") else {
        return Err((StatusCode::BAD_REQUEST,"Provide a new machine UUID, SSH host key and reimage record."));
    };
    if input.revision <= 0 || input.operation_id.is_nil() || input.machine_id.is_nil()
        || key.len() != 43 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
        || !(1..=512).contains(&input.reference.trim().chars().count())
    {
        return Err((StatusCode::BAD_REQUEST,"Provide a new machine UUID, SSH host key and reimage record."));
    }
    let settings = app.config.managed_vks_executor.as_ref().ok_or(unavailable)?;
    let (input, work, replay) = task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        if let Some(row) = db.query_opt(
            "SELECT previous_revision+1 FROM vmotter.vks_control_plane_reimages
             WHERE operation_id=$1 AND host_id=$2 AND previous_revision=$3
               AND replacement_machine_id=$4 AND replacement_host_key_fingerprint=$5 AND reference=$6",
            &[&input.operation_id,&id,&input.revision,&input.machine_id,&input.host_key_fingerprint,&input.reference.trim()],
        ).map_err(internal)? {
            return Ok((input,Value::Null,Some(row.get::<_, i64>(0))));
        }
        let row = db.query_opt(
            "SELECT jsonb_build_object('operation_id',operation_id,'cluster_id',cluster_id,'project_id',project_id,
                'generation',generation,'vpc_id',vpc_id,'host_id',host_id,'management_address',host(management_address),
                'kubernetes_version',kubernetes_version,'host_revision',revision,'phase','preflight',
                'mode','inspect','attempt',1,'reimage',true)
             FROM vmotter.vks_returnable_master_hosts
             WHERE host_id=$1 AND revision=$2 AND operation_id=$3
                 AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms internal WHERE internal.host_id=$1)
                 AND machine_id<>$4 AND host_key_fingerprint<>$5",
            &[&id,&input.revision,&input.operation_id,&input.machine_id,&input.host_key_fingerprint],
        ).map_err(internal)?.ok_or(conflict)?;
        let mut work: Value = row.get(0);
        work["machine_id"] = json!(input.machine_id);
        work["host_key_fingerprint"] = json!(input.host_key_fingerprint);
        Ok((input,work,None))
    }).await.map_err(internal)??;
    if let Some(revision) = replay {
        return Ok(Json(json!({"id":id,"revision":revision,"state":"eligible"})));
    }
    let inspected: Value = tokio::time::timeout(
        Duration::from_secs(30), crate::vks::managed_execution::exchange(settings, &work),
    ).await.map_err(|_| unavailable)?.map_err(|_| unavailable)?;
    if inspected["outcome"] != "complete" || inspected["reimage"] != true
        || !["operation_id","cluster_id","generation","machine_id","host_key_fingerprint","phase"]
            .iter().all(|key| inspected[*key] == work[*key])
    {
        return Err(conflict);
    }
    let actor = principal.map(|Extension(auth::Principal(id))| id);
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let actor = auth::audit_actor(&mut tx,actor).map_err(internal)?;
        let revision: i64 = tx.query_one(
            "SELECT vmotter.return_reimaged_vks_host($1,$2,$3,$4,$5,$6,$7)",
            &[&id,&input.revision,&input.operation_id,&input.machine_id,&input.host_key_fingerprint,&actor,&input.reference.trim()],
        ).map_err(|error| match error.code().map(SqlState::code) {
            Some("P7402" | "23505") => conflict,
            _ => internal(error),
        })?.get(0);
        tx.commit().map_err(internal)?;
        Ok(Json(json!({"id":id,"revision":revision,"state":"eligible"})))
    }).await.map_err(internal)?
}

pub(super) async fn register_host(
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<HostRegistration>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !input.management_address.is_private() || input.machine_id.is_nil() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provide a private management address and machine identity.",
        ));
    }
    let actor = principal.map(|Extension(auth::Principal(id))| id);
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let actor = auth::audit_actor(&mut tx,actor).map_err(internal)?;
        let id: Uuid = tx.query_one(
            "INSERT INTO vmotter.vks_control_plane_hosts(
                 machine_id,management_address,host_key_fingerprint,region_id,zone_id,kubernetes_version,registered_by)
             VALUES ($1,$2::text::inet,$3,$4,$5,$6,$7) RETURNING id",
            &[&input.machine_id,&input.management_address.to_string(),&input.host_key_fingerprint,
              &input.region_id,&input.zone_id,&input.kubernetes_version,&actor],
        ).map_err(registration_error)?.get(0);
        if let Some(job) = input.internal_vm_job_id {
            let bound = tx.query_one("SELECT vmotter.bind_vks_internal_master($1,$2)", &[&id,&job])
                .map_err(registration_error)?.get::<_,bool>(0);
            if !bound {
                return Err((StatusCode::CONFLICT,"Provide a dedicated internal VM whose managed address matches this host."));
            }
        }
        tx.execute(
            "INSERT INTO vmotter.vks_control_plane_host_events(host_id,revision,state,actor_id)
             VALUES ($1,1,'registered',$2)", &[&id,&actor],
        ).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok((StatusCode::CREATED,Json(json!({"id":id,"revision":1}))))
    }).await.map_err(internal)?
}

fn registration_error(error: postgres::Error) -> ApiError {
    match error.code() {
        Some(&SqlState::UNIQUE_VIOLATION) => (
            StatusCode::CONFLICT,
            "VKS host or address is already registered.",
        ),
        Some(&SqlState::CHECK_VIOLATION | &SqlState::FOREIGN_KEY_VIOLATION) => (
            StatusCode::BAD_REQUEST,
            "Invalid VKS host identity, version or location.",
        ),
        _ => internal(error),
    }
}

pub(super) async fn review_host(
    Path(id): Path<Uuid>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<HostReview>,
) -> Result<Json<Value>, ApiError> {
    let reference = input.reference.trim().to_owned();
    if reference.is_empty() || reference.chars().count() > 512 || input.revision <= 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provide a verification or quarantine reference.",
        ));
    }
    let actor = principal.map(|Extension(auth::Principal(id))| id);
    let state = if input.eligible {
        "eligible"
    } else {
        "quarantined"
    };
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let actor = auth::audit_actor(&mut tx,actor).map_err(internal)?;
        let row = tx.query_opt(
            "SELECT revision FROM vmotter.vks_control_plane_hosts WHERE id=$1 FOR UPDATE", &[&id],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND,"VKS host not found."))?;
        if row.get::<_,i64>(0)!=input.revision {
            return Err((StatusCode::CONFLICT, "VKS host changed. Reload before saving."));
        }
        if input.eligible && tx.query_opt(
            "SELECT 1 FROM vmotter.vks_control_plane_reservations WHERE host_id=$1
             UNION ALL SELECT 1 FROM vmotter.vks_internal_master_vms WHERE host_id=$1 AND retired_at IS NOT NULL",
            &[&id],
        ).map_err(internal)?.is_some() {
            return Err((StatusCode::CONFLICT, "The VKS host still belongs to a cluster."));
        }
        let revision: i64 = tx.query_one(
            "UPDATE vmotter.vks_control_plane_hosts SET state=$2,revision=revision+1,
                 verified_at=CASE WHEN $2='eligible' THEN now() END,
                 verified_by=CASE WHEN $2='eligible' THEN $3::uuid END,
                 verification_reference=CASE WHEN $2='eligible' THEN $4::text END
             WHERE id=$1 RETURNING revision",
            &[&id,&state,&actor,&reference],
        ).map_err(internal)?.get(0);
        tx.execute(
            "INSERT INTO vmotter.vks_control_plane_host_events(host_id,revision,state,actor_id,reference)
             VALUES ($1,$2,$3,$4,$5)", &[&id,&revision,&state,&actor,&reference],
        ).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok(Json(json!({"id":id,"revision":revision,"state":state})))
    }).await.map_err(internal)?
}

#[derive(Deserialize)]
pub(super) struct InventoryQuery {
    #[serde(default)]
    history: bool,
    search: Option<String>,
    after: Option<Uuid>,
}

pub(super) async fn admin_inventory(
    Query(input): Query<InventoryQuery>,
) -> Result<Json<Value>, ApiError> {
    let search = input.search.as_deref().map(str::trim).filter(|value| !value.is_empty());
    if search.is_some_and(|value| value.len() > 128) {
        return Err((StatusCode::BAD_REQUEST, "Search is too long."));
    }
    let search = search.map(str::to_owned);
    task::spawn_blocking(move || -> anyhow::Result<_> {
        let rows = crate::storage::connect()?.query(
            include_str!(concat!(env!("OUT_DIR"), "/vks_inventory.sql")), &[&input.history,&search,&input.after],
        )?;
        let has_more = rows.len()>50;
        let items: Vec<Value> = rows.into_iter().take(50).map(|row| row.get(0)).collect();
        let next = has_more.then(|| &items[49]["id"]);
        Ok(Json(json!({"items":items,"next":next})))
    }).await.map_err(internal)?.map_err(internal)
}

const CLUSTER_OPTIONS_SQL: &str = "SELECT v.id,v.name,r.id,r.name,z.id,z.name,h.kubernetes_version,
             coalesce((SELECT CASE scope WHEN 'user' THEN 'user_limit' WHEN 'zone' THEN 'zone_limit' ELSE 'cluster_limit' END
              FROM vmotter.vks_control_plane_limits(m.project_id,m.user_id,r.id,v.id,z.id)
              WHERE occupied>=maximum ORDER BY scope='user' DESC,scope='zone' DESC LIMIT 1),
              CASE WHEN bool_and(x.host_id IS NOT NULL) THEN 'no_available_control_plane' END) AS blocked
             FROM vmotter.project_members m
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             JOIN vmotter.vpcs v ON v.project_id=m.project_id AND v.id=ANY($3)
             JOIN vmotter.network_regions r ON r.id=v.region_id
             JOIN vmotter.network_zones z ON z.region_id=r.id
             JOIN vmotter.vks_control_plane_hosts h ON h.region_id=r.id AND h.zone_id=z.id
             LEFT JOIN vmotter.vks_control_plane_reservations x ON x.host_id=h.id
             WHERE m.project_id=$1 AND m.user_id=$2 AND m.role='operator'
               AND h.state='eligible' AND h.verified_at>now()-interval '24 hours'
               AND EXISTS (SELECT 1 FROM vmotter.subnets s WHERE s.vpc_id=v.id AND s.region_id=r.id AND s.zone_id=z.id)
             GROUP BY v.id,r.id,z.id,h.kubernetes_version,m.project_id,m.user_id
             ORDER BY r.name,z.name,v.name,h.kubernetes_version";

const CLUSTER_UNAVAILABLE_REASON_SQL: &str = "SELECT CASE
                    WHEN NOT EXISTS (
                        SELECT 1 FROM vmotter.project_members m
                        JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
                        WHERE m.project_id=$1 AND m.user_id=$2 AND m.role='operator'
                    ) THEN 'operator_required'
                    WHEN NOT EXISTS (
                        SELECT 1 FROM vmotter.vpcs v JOIN vmotter.subnets s ON s.vpc_id=v.id
                        WHERE v.project_id=$1 AND v.id=ANY($3)
                    ) THEN 'no_approved_network'
                    ELSE 'no_available_control_plane'
                END";

#[derive(Deserialize)]
pub(super) struct ClusterOptionsQuery {
    #[serde(default)]
    status: bool,
}

pub(super) async fn cluster_options(
    State(app): State<App>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Query(query): Query<ClusterOptionsQuery>,
) -> Result<Json<Value>, ApiError> {
    let include_status = query.status;
    let reply = move |reason: Option<&str>, options: Vec<Value>| {
        Json(if include_status { json!({ "reason": reason, "options": options }) } else { json!(options) })
    };
    let Some(settings) = app.config.managed_vks_executor.as_ref().filter(|s| s.accept_requests) else {
        return Ok(reply(Some("admission_disabled"), Vec::new()));
    };
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Ok(reply(Some("operator_required"), Vec::new()));
    };
    let vpcs: Vec<_> = settings.approved_vpcs.iter().copied().collect();
    task::spawn_blocking(move || -> anyhow::Result<_> {
        let mut db = crate::storage::connect()?;
        let mut rows = db.query(CLUSTER_OPTIONS_SQL, &[&project, &actor, &vpcs])?;
        let blocked = rows.iter().filter_map(|r| r.get::<_, Option<String>>("blocked"))
            .min_by_key(|reason| match reason.as_str() {
                "user_limit" => 0,
                "cluster_limit" => 1,
                "zone_limit" => 2,
                _ => 3,
            });
        rows.retain(|r| r.get::<_, Option<&str>>("blocked").is_none());
        if rows.is_empty() && include_status {
            if let Some(reason) = blocked {
                return Ok(reply(Some(&reason), Vec::new()));
            }
            let status = db.query_one(
                CLUSTER_UNAVAILABLE_REASON_SQL,
                &[&project, &actor, &vpcs],
            )?;
            return Ok(reply(Some(status.get::<_, &str>(0)), Vec::new()));
        }
        Ok(reply(None, rows.into_iter().map(|r| json!({
            "vpc_id":r.get::<_,Uuid>(0),"vpc":r.get::<_,String>(1),
            "region_id":r.get::<_,Uuid>(2),"region":r.get::<_,String>(3),
            "zone_id":r.get::<_,Uuid>(4),"zone":r.get::<_,String>(5),"version":r.get::<_,String>(6),
        })).collect()))
    }).await.map_err(internal)?.map_err(internal)
}

pub(super) async fn list_clusters(
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "Sign in to the Console to view clusters."));
    };
    task::spawn_blocking(move || -> anyhow::Result<_> {
        let rows = crate::storage::connect()?.query(
            "SELECT jsonb_build_object('id',c.id,'name',c.name,'region_id',c.region_id,'vpc_id',c.vpc_id,
                'version',c.kubernetes_version,'generation',c.generation,'desired_state',c.desired_state,
                'observed_state',c.observed_state,'can_manage',m.role='operator',
                'can_delete',m.role='operator' AND c.owner_user_id=$2,'operation_id',op.id,'operation_state',op.state,
                'operation_phase',op.phase,'operation_failure',op.failure_code,
                'operation_attempts',op.attempts,
                'api_endpoint',CASE WHEN c.api_tls_generation=c.generation THEN 'https://'||c.api_hostname||':'||$3::int END,
                'web_hostname',CASE WHEN c.desired_state='present' THEN c.web_hostname END,
                'web_alias_requests',CASE WHEN c.desired_state='present' THEN COALESCE((
                    SELECT jsonb_agg(jsonb_build_object('hostname',a.hostname,'route',a.route_name,
                        'status',CASE WHEN a.request_count>1 THEN 'duplicate'
                            WHEN a.owner_active AND NOT a.owner_matches THEN 'conflict'
                            WHEN a.owner_active AND a.owner_matches THEN 'dns_verified' ELSE 'pending' END,
                        'txt_name',CASE WHEN m.role='operator' THEN '_vmotter.'||a.hostname END,
                        'txt_value',CASE WHEN m.role='operator' THEN 'vmotter-vks='||a.ownership_challenge::text END)
                        ORDER BY a.hostname,a.route_name)
                    FROM (
                        SELECT r.hostname,r.route_name,r.ownership_challenge,
                           count(*) OVER (PARTITION BY r.hostname) AS request_count,
                           COALESCE(o.verified_until>clock_timestamp(),false) AS owner_active,
                           (o.cluster_id,o.route_uid,o.cluster_generation,o.route_generation)
                             =(r.cluster_id,r.route_uid,r.cluster_generation,r.route_generation) AS owner_matches
                        FROM vmotter.vks_web_alias_requests r
                        LEFT JOIN vmotter.vks_web_alias_owners o ON o.hostname=r.hostname
                        WHERE r.cluster_id=c.id AND r.cluster_generation=c.generation
                            AND r.observed_until>clock_timestamp()
                    ) a
                ),'[]'::jsonb) ELSE '[]'::jsonb END)
             FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$2
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             LEFT JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
             WHERE c.project_id=$1 AND c.kind='managed' ORDER BY c.created_at DESC,c.id",
            &[&project,&actor,&i32::from(vmotter_edge::KUBERNETES_API_PORT)],
        )?;
        Ok(Json(rows.into_iter().map(|row| row.get(0)).collect()))
    }).await.map_err(internal)?.map_err(internal)
}

pub(super) async fn list_operations(
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let row = crate::storage::connect().map_err(internal)?.query_opt(
            "SELECT coalesce((SELECT jsonb_agg(to_jsonb(o) ORDER BY o.generation DESC) FROM (
                SELECT id,generation,kind,state,phase,failure_code,updated_at
                FROM vmotter.vks_cluster_operations WHERE cluster_id=c.id AND project_id=c.project_id
                ORDER BY generation DESC LIMIT 50
             ) o),'[]'::jsonb)
             FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed'",
            &[&cluster,&project,&actor],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND,"Managed VKS cluster not found."))?;
        Ok(Json(row.get::<_, postgres::types::Json<Vec<Value>>>(0).0))
    }).await.map_err(internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreflightRetry {
    generation: i64,
    failed_attempt: i32,
}

pub(super) async fn retry_preflight(
    State(app): State<App>,
    Path((cluster, operation)): Path<(Uuid, Uuid)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<PreflightRetry>,
) -> Result<(StatusCode, Json<Value>), CreateFailure> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err(create_failure(StatusCode::FORBIDDEN, "managed_vks_operator_required"));
    };
    if !app.config.managed_vks_executor.as_ref().is_some_and(|s| s.accept_requests) {
        return Err(create_failure(StatusCode::SERVICE_UNAVAILABLE, "managed_vks_unavailable"));
    }
    task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(admission_error_db)?;
        let accepted: bool = db.query_one(
            "SELECT vmotter.retry_vks_preflight($1,$2,$3,$4,$5,$6)",
            &[&actor,&project,&cluster,&operation,&input.generation,&input.failed_attempt],
        ).map_err(admission_error)?.get(0);
        if !accepted {
            return Err(create_failure(StatusCode::CONFLICT, "vks_preflight_retry_conflict"));
        }
        Ok((StatusCode::ACCEPTED,Json(json!({"operation_id":operation}))))
    }).await.map_err(admission_error_db)?
}

pub(super) async fn list_worker_groups(
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let rows = db.query_opt(
            "SELECT coalesce(jsonb_agg(g.data ORDER BY g.name) FILTER (WHERE g.data IS NOT NULL),'[]'::jsonb)
             FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             JOIN vmotter.vks_observed_workers observation ON observation.cluster_id=c.id
             LEFT JOIN LATERAL (
                 SELECT w.name,jsonb_build_object('id',w.id,'name',w.name,'subnet_id',w.subnet_id,
                     'release_id',w.release_id,'template_id',w.template_id,'template_revision',w.template_revision,
                     'revision',w.revision,'desired',w.desired_count,
                     'failed',count(r.id) FILTER (WHERE r.state='failed'),
                     'release_enabled',release.enabled,
                     'rollout',(SELECT jsonb_build_object('id',rollout.id,'state',rollout.state,'reason',rollout.reason,'release_id',rollout.release_id)
                         FROM vmotter.vks_managed_worker_rollouts rollout WHERE rollout.group_id=w.id
                         ORDER BY rollout.updated_at DESC LIMIT 1),
                     'provisioning',count(r.id) FILTER (WHERE r.state='provisioning' AND r.retirement IS NULL),
                     'joining',count(r.id) FILTER (WHERE r.state='joining' AND r.retirement IS NULL),
                     'join_blocked',count(r.id) FILTER (WHERE r.state='joining' AND r.join_failure_code IS NOT NULL
                         AND r.retirement IS NULL),
                     'reclaim_blocked',count(r.id) FILTER (WHERE r.retirement_error IS NOT NULL),
                     'retiring',w.retirement_requested_at IS NOT NULL,
                     'reclaiming',count(r.retirement),
                     'ready',count(r.id) FILTER (WHERE r.state='ready' AND r.retirement IS NULL),
                     'confirmed_ready',CASE WHEN observation.ready_uids IS NOT NULL THEN
                         count(r.id) FILTER (WHERE r.confirmed_ready) END,
                     'nodes_observed_at',observation.checked_at,
                     'awaiting_host',count(r.id) FILTER (WHERE r.state='awaiting_host'),
                     'reserved',count(r.id)) AS data
                 FROM vmotter.vks_worker_groups w
                 JOIN vmotter.vks_worker_releases release ON release.id=w.release_id
                 LEFT JOIN vmotter.vks_node_health r ON r.group_id=w.id AND r.project_id=w.project_id
                 WHERE w.cluster_id=c.id AND w.project_id=c.project_id AND w.retired_at IS NULL
                 GROUP BY w.id,release.id
             ) g ON true
             WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed' GROUP BY c.id",
            &[&cluster,&project,&actor],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND,"Managed VKS cluster not found."))?;
        Ok(Json(rows.get::<_, postgres::types::Json<Vec<Value>>>(0).0))
    }).await.map_err(internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClusterRequest {
    name: String,
    region_id: Uuid,
    vpc_id: Uuid,
    zone_id: Option<Uuid>,
    version: String,
}

type CreateFailure = (StatusCode, Json<Value>);

fn create_failure(status: StatusCode, code: &'static str) -> CreateFailure {
    (status, Json(json!({"code":code})))
}

pub(super) async fn create_cluster(
    State(app): State<App>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    headers: axum::http::HeaderMap,
    Json(input): Json<ClusterRequest>,
) -> Result<(StatusCode, Json<Value>), CreateFailure> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err(create_failure(
            StatusCode::FORBIDDEN,
            "managed_vks_operator_required",
        ));
    };
    let settings = app
        .config
        .managed_vks_executor
        .as_ref()
        .filter(|s| s.accept_requests)
        .ok_or_else(|| {
            create_failure(StatusCode::SERVICE_UNAVAILABLE, "managed_vks_unavailable")
        })?;
    if !settings.approved_vpcs.contains(&input.vpc_id) {
        return Err(create_failure(
            StatusCode::BAD_REQUEST,
            "invalid_vks_network",
        ));
    }
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| create_failure(StatusCode::BAD_REQUEST, "invalid_idempotency_key"))?
        .to_owned();

    let api_suffix = settings.api_suffix.clone();
    let web_suffix = settings.web_suffix.clone();
    task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(admission_error_db)?;
        let mut tx = db.transaction().map_err(admission_error_db)?;
        let result = tx.query_one(
            "SELECT cluster_id,operation_id FROM vmotter.admit_vks_cluster($1,$2,$3,$4,$5,$6,$7,$8)",
            &[&actor,&project,&key,&input.name,&input.region_id,&input.vpc_id,&input.version,&input.zone_id],
        ).map_err(admission_error)?;
        let cluster_id: Uuid = result.get(0);
        let operation_id: Uuid = result.get(1);
        if let Some(suffix) = api_suffix {
            let hostname = format!("vks-{}.{}",cluster_id.simple(),suffix);
            tx.execute(
                "UPDATE vmotter.vks_clusters c SET api_hostname=$2,web_hostname=$4
                 FROM vmotter.vks_cluster_operations op
                 WHERE c.id=$1 AND c.api_hostname IS NULL AND op.id=$3 AND op.cluster_id=c.id
                   AND op.state='queued' AND op.phase='preflight' AND op.attempts=0",
                &[&cluster_id,&hostname,&operation_id,&web_suffix.as_ref().map(|suffix| format!("vks-{}.{suffix}",cluster_id.simple()))],
            ).map_err(admission_error_db)?;
        }
        tx.commit().map_err(admission_error_db)?;
        Ok((StatusCode::ACCEPTED,Json(json!({"cluster_id":cluster_id,"operation_id":operation_id}))))
    }).await.map_err(|_| create_failure(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"))?
}

fn admission_error_db(_error: impl std::fmt::Display) -> CreateFailure {
    create_failure(StatusCode::SERVICE_UNAVAILABLE, "capacity_unknown")
}

fn admission_error(error: postgres::Error) -> CreateFailure {
    let (status, code) = match error.code().map(SqlState::code) {
        Some("P7401") => (StatusCode::CONFLICT, "quota_exceeded"),
        Some("P7402") => (StatusCode::CONFLICT, "idempotency_conflict"),
        Some("P7403") => (StatusCode::CONFLICT, "capacity_unavailable"),
        Some("42501") => (StatusCode::FORBIDDEN, "managed_vks_operator_required"),
        Some("22023") => (StatusCode::BAD_REQUEST, "invalid_vks_request"),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "capacity_unknown"),
    };
    create_failure(status, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn personal_logins_isolate_resources_and_monitoring() -> anyhow::Result<()> {
        use crate::identity::accounts;

        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let admin = accounts::installation_admin(&mut db)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let mut owners = Vec::new();
        for name in ["account-a", "account-b"] {
            let password = Uuid::new_v4().to_string();
            accounts::create(serde_json::from_value(json!({
                "username": name, "password": password,
            }))?, Some(admin)).unwrap();
            let mut tx = db.transaction()?;
            let accounts::Login::Managed(cookie) = accounts::login(&mut tx, name, &password, false)?
                else { panic!("Console login failed") };
            let key = auth::session_hash(cookie);
            let session = accounts::session(&mut tx, &key)?.unwrap();
            tx.commit()?;
            owners.push((session.user_id, session.project.unwrap(), key));
        }
        db.batch_execute(
            "INSERT INTO vmotter.network_regions(name) VALUES ('lab');
             INSERT INTO vmotter.network_zones(name,region_id) SELECT 'lab-a',id FROM vmotter.network_regions;
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
                SELECT p.id,r.id,'home' FROM vmotter.projects p CROSS JOIN vmotter.network_regions r
                WHERE p.personal_owner_id IS NOT NULL;
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
                SELECT v.id,z.id,z.region_id,'main',('172.30.'||row_number() OVER ()||'.0/24')::cidr,
                       4100+row_number() OVER ()
                FROM vmotter.vpcs v JOIN vmotter.network_zones z USING(region_id);
             INSERT INTO vmotter.vks_control_plane_hosts(machine_id,management_address,host_key_fingerprint,
                region_id,zone_id,kubernetes_version,registered_by,state,verified_by,verified_at,verification_reference)
                SELECT gen_random_uuid(),'10.1.0.5','SHA256:'||repeat('a',43),z.region_id,z.id,
                       '1.38.0',u.id,'eligible',u.id,now(),'test'
                FROM vmotter.network_zones z JOIN vmotter.users u ON u.username='admin';
             INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,
                    kubernetes_version,desired_state,observed_state)
                SELECT 'managed','same-name',v.project_id,p.personal_owner_id,v.region_id,v.id,'1.38.0','present','ready'
                FROM vmotter.vpcs v JOIN vmotter.projects p ON p.id=v.project_id;
             INSERT INTO vmotter.jobs(id,request_id,host,name,image,status,result,project_id,private_dns_label,public_dns_label)
                SELECT gen_random_uuid(),gen_random_uuid(),'worker',p.owner,'test','succeeded',
                       jsonb_build_object('id',gen_random_uuid()),p.id,p.owner||'-in',p.owner||'-out'
                FROM vmotter.projects p WHERE p.personal_owner_id IS NOT NULL;"
        )?;
        let vpcs: Vec<Uuid> = db.query("SELECT id FROM vmotter.vpcs", &[])?
            .iter().map(|row| row.get(0)).collect();
        assert_eq!(vpcs.len(), 2);
        for (user, owner, key) in owners {
            let job: Uuid = db.query_one(
                "SELECT id FROM vmotter.jobs WHERE project_id<>$1", &[&owner],
            )?.get(0);
            assert!(jobs::get_in_project(job, &owner)?.is_none());
            assert!(!jobs::request_deletion(job, &owner)?);
            let sessions = super::super::observation_policy::SESSION_ROWS;
            let grant = db.query_one(
                &format!("SELECT s.user_id, p.id FROM ({sessions}) s
                          JOIN vmotter.projects p ON p.observation_id=s.project
                          WHERE s.token_hash=$2 AND s.role='project'"),
                &[&None::<&[u8]>, &&key[..]],
            )?;
            assert_eq!(grant.get::<_, Uuid>(0), user);
            assert_eq!(grant.get::<_, &str>(1), owner);
            let placements = db.query(CLUSTER_OPTIONS_SQL, &[&owner, &user, &vpcs])?;
            assert_eq!(placements.len(), 1);
            let scope = || Extension(auth::ProjectScope(owner.clone()));
            let actor = || Some(Extension(auth::Principal(user)));
            let Json(clusters) = runtime.block_on(list_clusters(scope(), actor())).unwrap();
            assert_eq!(clusters.len(), 1);
            assert_eq!(clusters[0]["vpc_id"], placements[0].get::<_, Uuid>(0).to_string());
            let own: Uuid = serde_json::from_value(clusters[0]["id"].clone())?;
            let other: Uuid = db.query_one(
                "SELECT id FROM vmotter.vks_clusters WHERE kind='managed' AND owner_user_id<>$1", &[&user],
            )?.get(0);
            let credentials = |id| runtime.block_on(super::super::vks_access::credentials(Path(id), scope(), actor()));
            assert!(credentials(own).is_ok());
            assert_eq!(credentials(other).unwrap_err().0, StatusCode::NOT_FOUND);
            let denied = db.query_one(
                "SELECT vmotter.request_vks_cluster_deletion($1,$2,$3,1,'delete',$3,true)",
                &[&user, &owner, &other],
            ).unwrap_err();
            assert_eq!(denied.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn installation_login_sees_existing_clusters_without_taking_ownership() -> anyhow::Result<()> {
        use axum::{Router, body::{Body, to_bytes}, http::{Request, header}, middleware, routing::{get, post}};
        use std::sync::Arc;
        use tower::ServiceExt;

        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('other','other');
             UPDATE vmotter.vks_quota_policies SET maximum=3 WHERE scope='global';
             INSERT INTO vmotter.users(username,password_hash) VALUES ('creator','disabled');
             INSERT INTO vmotter.project_members(project_id,user_id,role)
             SELECT p.id,u.id,'operator' FROM vmotter.projects p CROSS JOIN vmotter.users u;
             INSERT INTO vmotter.network_regions(name) VALUES ('lab');
             INSERT INTO vmotter.network_zones(region_id,name) SELECT id,'lab-a' FROM vmotter.network_regions;
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
             SELECT p.id,r.id,'vpc' FROM vmotter.projects p CROSS JOIN vmotter.network_regions r;
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
             SELECT v.id,z.id,z.region_id,'subnet',
                    CASE v.project_id WHEN 'default' THEN '172.22.1.0/24'::cidr ELSE '172.22.2.0/24'::cidr END,
                    CASE v.project_id WHEN 'default' THEN 4101 ELSE 4102 END
             FROM vmotter.vpcs v JOIN vmotter.network_zones z USING(region_id);
             INSERT INTO vmotter.vks_control_plane_hosts(machine_id,management_address,host_key_fingerprint,
                 region_id,zone_id,kubernetes_version,registered_by,state,verified_by,verified_at,verification_reference)
             SELECT gen_random_uuid(),'10.1.0.1'::inet+n,'SHA256:'||repeat('z',43),z.region_id,z.id,
                 '1.38.0',u.id,'eligible',u.id,now(),'test'
             FROM vmotter.network_zones z CROSS JOIN vmotter.users u CROSS JOIN generate_series(1,3) n;
             SELECT vmotter.admit_vks_cluster(u.id,v.project_id,v.project_id,v.project_id,v.region_id,v.id,'1.38.0',NULL)
             FROM vmotter.vpcs v CROSS JOIN vmotter.users u;",
        )?;
        let token = Uuid::new_v4().to_string();
        let password = Uuid::new_v4().to_string();
        let router = |shared| -> anyhow::Result<Router> {
            let auth = Arc::new(auth::Auth::with_credentials(
                token.clone(), Some(auth::hash_password(&password)?), None, shared,
            )?);
            Ok(Router::new()
                .route("/vks/clusters", get(list_clusters))
                .layer(middleware::from_fn_with_state((auth.clone(), true), auth::authenticate))
                .route("/login", post(auth::console_login).with_state(auth)))
        };
        let runtime = tokio::runtime::Runtime::new()?;
        let app = router(true)?;
        let response = runtime.block_on(app.clone().oneshot(Request::post("/login")
            .header(header::HOST, "console.example.org")
            .header(header::ORIGIN, "https://console.example.org")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"username":"admin","password":password}).to_string()))?))?;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE].to_str()?.split(';').next().unwrap();
        crate::storage::initialize()?;
        for app in [app.clone(), router(false)?] {
            let response = runtime.block_on(app.oneshot(Request::get("/vks/clusters")
                .header(header::COOKIE, cookie).body(Body::empty())?))?;
            assert_eq!(response.status(), StatusCode::OK);
            let body = runtime.block_on(to_bytes(response.into_body(), 65536))?;
            let clusters: Vec<Value> = serde_json::from_slice(&body)?;
            assert_eq!(clusters.len(), 1);
            assert_eq!(clusters[0]["name"], "default");
            assert_eq!(clusters[0]["can_manage"], true);
            assert_eq!(clusters[0]["can_delete"], false);
        }
        let response = runtime.block_on(app.oneshot(Request::get("/vks/clusters")
            .header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty())?))?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let row = db.query_one(
            "SELECT u.id,u.password_hash IS NULL,m.role FROM vmotter.users u
             JOIN vmotter.project_members m ON m.user_id=u.id WHERE u.username='admin'", &[])?;
        assert!(row.get::<_,bool>(1));
        assert_eq!(row.get::<_,&str>(2), "operator");
        let actor: Uuid = row.get(0);
        let reason = db.query_one(CLUSTER_UNAVAILABLE_REASON_SQL, &[&"default", &actor, &Vec::<Uuid>::new()])?;
        assert_eq!(reason.get::<_,&str>(0), "no_approved_network");
        db.query_one(
            "SELECT vmotter.admit_vks_cluster($1,project_id,'new','new',region_id,id,'1.38.0',NULL)
             FROM vmotter.vpcs WHERE project_id='default'", &[&actor])?;
        assert_eq!(db.query_one(
            "SELECT owner_user_id FROM vmotter.vks_clusters WHERE name='new'", &[])?.get::<_,Uuid>(0), actor);
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn admission_reserves_one_eligible_host_and_replays_the_same_operation() -> anyhow::Result<()> {
        let http = tokio::runtime::Runtime::new()?;
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('alice','alice'),('other','other');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('alice','test'),('other','test');
             INSERT INTO vmotter.project_members(project_id,user_id,role)
             SELECT 'alice',id,CASE username WHEN 'alice' THEN 'operator' ELSE 'viewer' END FROM vmotter.users;
             INSERT INTO vmotter.network_regions(name) VALUES ('lab');
             INSERT INTO vmotter.network_zones(region_id,name)
             SELECT r.id,n FROM vmotter.network_regions r CROSS JOIN (VALUES ('a'),('b')) x(n);
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
             SELECT 'alice',id,'vpc' FROM vmotter.network_regions;
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
             SELECT v.id,z.id,z.region_id,z.name,
               CASE WHEN z.name='a' THEN '172.30.1.0/24'::cidr ELSE '172.30.2.0/24'::cidr END,
               CASE WHEN z.name='a' THEN 4101 ELSE 4102 END
             FROM vmotter.network_zones z JOIN vmotter.vpcs v USING(region_id);",
        )?;
        let net = db.query_one("SELECT region_id,id FROM vmotter.vpcs", &[])?;
        let region: Uuid = net.get(0);
        let vpc: Uuid = net.get(1);
        let ids: Vec<Uuid> = db
            .query("SELECT id FROM vmotter.network_zones ORDER BY name", &[])?
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        let (a, b) = (ids[0], ids[1]);
        let users: Vec<Uuid> = db.query("SELECT id FROM vmotter.users WHERE username IN ('alice','other') ORDER BY username",&[])?
            .into_iter().map(|row| row.get(0)).collect();
        let (alice, other) = (users[0], users[1]);
        let mut hosts = Vec::new();
        for (address, zone) in [("10.20.1.10", a), ("10.20.2.10", b)] {
            let (_, Json(host)) = http
                .block_on(register_host(
                    Some(Extension(auth::Principal(alice))),
                    Json(HostRegistration {
                        machine_id: Uuid::new_v4(),
                        management_address: address.parse()?,
                        host_key_fingerprint: format!("SHA256:{}", "a".repeat(43)),
                        region_id: region,
                        zone_id: zone,
                        kubernetes_version: "1.38.0".into(),
                        internal_vm_job_id: None,
                    }),
                ))
                .unwrap();
            hosts.push(host["id"].as_str().unwrap().parse::<Uuid>()?);
        }

        const ADMIT: &str =
            "SELECT * FROM vmotter.admit_vks_cluster($1,'alice',$2,$3,$4,$5,'1.38.0',$6)";
        let request =
            |db: &mut postgres::Client, actor: Uuid, key: &str, name: &str, zone: Option<Uuid>| {
                db.query_one(ADMIT, &[&actor, &key, &name, &region, &vpc, &zone])
            };
        let code = |error: postgres::Error| error.code().unwrap().code().to_owned();
        assert_eq!(
            code(request(&mut db, other, "viewer", "test", None).unwrap_err()),
            "42501"
        );
        assert_eq!(
            code(request(&mut db, alice, "unverified", "test", Some(a)).unwrap_err()),
            "55000"
        );
        for id in &hosts {
            let _ = http
                .block_on(review_host(
                    Path(*id),
                    Some(Extension(auth::Principal(alice))),
                    Json(HostReview {
                        revision: 1,
                        eligible: true,
                        reference: "isolated host verification".into(),
                    }),
                ))
                .unwrap();
        }
        assert_eq!(db.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &vec![vpc]])?.len(), 2);
        assert!(db.query(CLUSTER_OPTIONS_SQL, &[&"alice", &other, &vec![vpc]])?.is_empty());
        assert!(db.query(CLUSTER_OPTIONS_SQL, &[&"other", &alice, &vec![vpc]])?.is_empty());
        assert!(db.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &Vec::<Uuid>::new()])?.is_empty());
        let reason = |db: &mut postgres::Client, actor: Uuid, approved: Vec<Uuid>| -> anyhow::Result<String> {
            Ok(db.query_one(CLUSTER_UNAVAILABLE_REASON_SQL, &[&"alice", &actor, &approved])?.get(0))
        };
        assert_eq!(reason(&mut db, other, vec![vpc])?, "operator_required");
        assert_eq!(reason(&mut db, alice, vec![])?, "no_approved_network");
        let mut unavailable = db.transaction()?;
        unavailable.execute("UPDATE vmotter.vks_control_plane_hosts SET verified_at=now()-interval '25 hours'", &[])?;
        assert!(unavailable.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &vec![vpc]])?.is_empty());
        assert_eq!(
            unavailable.query_one(CLUSTER_UNAVAILABLE_REASON_SQL, &[&"alice", &alice, &vec![vpc]])?.get::<_,String>(0),
            "no_available_control_plane"
        );
        unavailable.rollback()?;
        db.execute(
            "INSERT INTO vmotter.vks_quota_policies(scope,target,maximum) VALUES ('zone',$1,0)",
            &[&a.to_string()],
        )?;
        let slots = db.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &vec![vpc]])?;
        assert_eq!(slots[0].get::<_, &str>("blocked"), "zone_limit");
        assert_eq!(slots[1].get::<_, Option<&str>>("blocked"), None);
        let mut capped = db.transaction()?;
        capped.execute("INSERT INTO vmotter.vks_quota_policies(scope,target,maximum) VALUES ('user','',0)", &[])?;
        let slots = capped.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &vec![vpc]])?;
        assert!(slots.iter().all(|row| row.get::<_, &str>("blocked") == "user_limit"));
        capped.rollback()?;
        assert_eq!(
            code(request(&mut db, alice, "blocked", "test", Some(a)).unwrap_err()),
            "P7401"
        );
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_control_plane_reservations",
                &[]
            )?
            .get::<_, i64>(0),
            0
        );
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_clusters WHERE kind='managed'",
                &[]
            )?
            .get::<_, i64>(0),
            0
        );

        let start = std::sync::Arc::new(std::sync::Barrier::new(20));
        let replay: Vec<_> = (0..20)
            .map(|_| {
                let start = start.clone();
                std::thread::spawn(move || -> anyhow::Result<(Uuid, Uuid)> {
                    let mut db = crate::storage::connect()?;
                    start.wait();
                    let row = db.query_one(
                        ADMIT,
                        &[&alice, &"retry", &"test", &region, &vpc, &None::<Uuid>],
                    )?;
                    Ok((row.get(0), row.get(1)))
                })
            })
            .collect();
        let operations = replay
            .into_iter()
            .map(|worker| worker.join().expect("admission thread"))
            .collect::<anyhow::Result<Vec<_>>>()?;
        assert!(operations.iter().all(|entry| *entry == operations[0]));
        let (cluster, operation) = operations[0];
        db.execute(
            "UPDATE vmotter.project_members SET role='operator' WHERE user_id=$1",
            &[&other],
        )?;
        assert_eq!(
            code(request(&mut db, other, "retry", "test", None).unwrap_err()),
            "P7402"
        );
        assert_eq!(
            code(request(&mut db, alice, "retry", "changed", None).unwrap_err()),
            "P7402"
        );
        assert_eq!(
            code(request(&mut db, alice, "second", "test", Some(b)).unwrap_err()),
            "P7403"
        );
        let row = db.query_one(
            "SELECT host_id FROM vmotter.vks_control_plane_reservations",
            &[],
        )?;
        assert_eq!(row.get::<_, Uuid>(0), hosts[1]);
        let row = db.query_one(
            "SELECT zone_id FROM vmotter.vks_cluster_placements WHERE cluster_id=$1",
            &[&cluster],
        )?;
        assert_eq!(row.get::<_, Uuid>(0), b);
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_quota_claims WHERE cluster_id=$1",
                &[&cluster]
            )?
            .get::<_, i64>(0),
            6
        );

        let listed = http
            .block_on(list_clusters(
                Extension(auth::ProjectScope("alice".into())),
                Some(Extension(auth::Principal(alice))),
            ))
            .unwrap()
            .0;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["operation_id"], operation.to_string());
        assert_eq!(listed[0]["can_manage"], true);
        assert_eq!(listed[0]["can_delete"], true);
        let slots = db.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &vec![vpc]])?;
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].get::<_, &str>("blocked"), "zone_limit");
        assert_eq!(slots[1].get::<_, &str>("blocked"), "no_available_control_plane");
        let mut capped = db.transaction()?;
        capped.execute("INSERT INTO vmotter.vks_quota_policies(scope,target,maximum) VALUES ('zone',$1,1)", &[&b.to_string()])?;
        let slots = capped.query(CLUSTER_OPTIONS_SQL, &[&"alice", &alice, &vec![vpc]])?;
        assert!(slots.iter().all(|row| row.get::<_, &str>("blocked") == "zone_limit"));
        capped.rollback()?;
        let operations = http.block_on(list_operations(
            Path(cluster),
            Extension(auth::ProjectScope("alice".into())),
            Some(Extension(auth::Principal(alice))),
        )).unwrap().0;
        assert_eq!(operations[0]["id"], operation.to_string());
        assert!(operations[0].get("request_hash").is_none());
        assert_eq!(http.block_on(list_operations(
            Path(cluster),
            Extension(auth::ProjectScope("other".into())),
            Some(Extension(auth::Principal(alice))),
        )).unwrap_err().0,StatusCode::NOT_FOUND);
        assert!(listed[0].get("management_address").is_none());
        let outside = http
            .block_on(list_clusters(
                Extension(auth::ProjectScope("other".into())),
                Some(Extension(auth::Principal(alice))),
            ))
            .unwrap()
            .0;
        assert!(outside.is_empty());
        let hostname = format!("vks-{}.api.example.net", cluster.simple());
        db.execute(
            "UPDATE vmotter.vks_clusters SET api_hostname=$2,observed_state='ready',
               control_plane_ca_fingerprint='SHA256:'||repeat('b',43) WHERE id=$1",
            &[&cluster, &hostname],
        )?;
        let targets = ["10.20.2.10".to_string()];
        assert!(
            super::super::edge_routes::managed_api_routes("api.example.net", &targets, 2000, 8)?
                .is_empty()
        );
        db.execute(
            "UPDATE vmotter.vks_clusters SET api_tls_generation=generation WHERE id=$1",
            &[&cluster],
        )?;
        db.execute("UPDATE vmotter.vks_cluster_operations SET state='succeeded',execution_host_revision=2 WHERE id=$1",&[&operation])?;
        let routes =
            super::super::edge_routes::managed_api_routes("api.example.net", &targets, 2000, 8)?;
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].hostname, hostname);
        assert_eq!(routes[0].target.to_string(), "10.20.2.10:6443");
        assert!(
            super::super::edge_routes::managed_api_routes("other.example.net", &targets, 2000, 8)?
                .is_empty()
        );
        assert!(
            super::super::edge_routes::managed_api_routes(
                "api.example.net",
                &["10.20.1.10".into()],
                2000,
                8
            )?
            .is_empty()
        );
        super::super::vks_access::verify_access_membership(&mut db, cluster, alice, other)?;
        let credentials = |actor, project: &str| http.block_on(super::super::vks_access::credentials(
            Path(cluster), Extension(auth::ProjectScope(project.into())), Some(Extension(auth::Principal(actor))),
        ));
        let own = credentials(alice,"alice").unwrap().0;
        assert_eq!(own.len(),1);
        assert_eq!(own[0]["role"],"operator");
        assert!(own[0].get("token").is_none());
        assert!(credentials(other,"alice").unwrap().0.is_empty());
        assert_eq!(credentials(alice,"other").unwrap_err().0,StatusCode::NOT_FOUND);

        let reassess = http.block_on(review_host(
            Path(hosts[1]),
            Some(Extension(auth::Principal(alice))),
            Json(HostReview {
                revision: 2,
                eligible: true,
                reference: "attempted reuse".into(),
            }),
        ));
        assert_eq!(reassess.unwrap_err().0, StatusCode::CONFLICT);
        let _ = http
            .block_on(review_host(
                Path(hosts[1]),
                Some(Extension(auth::Principal(alice))),
                Json(HostReview {
                    revision: 2,
                    eligible: false,
                    reference: "host offline".into(),
                }),
            ))
            .unwrap();
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_control_plane_reservations",
                &[]
            )?
            .get::<_, i64>(0),
            1
        );
        assert!(
            super::super::edge_routes::managed_api_routes("api.example.net", &targets, 2000, 8)?
                .is_empty()
        );
        db.execute(
            "UPDATE vmotter.project_members SET role='operator' WHERE user_id=$1",
            &[&other],
        )?;
        let remove = |db: &mut postgres::Client, actor, confirmation| {
            db.query_one(
                "SELECT vmotter.request_vks_cluster_deletion($1,'alice',$2,1,'delete',$3,true)",
                &[&actor, &cluster, &confirmation],
            )
        };
        assert_eq!(code(remove(&mut db, other, cluster).unwrap_err()), "42501");
        assert_eq!(
            code(remove(&mut db, alice, Uuid::new_v4()).unwrap_err()),
            "22023"
        );
        let removal: Uuid = remove(&mut db, alice, cluster)?.get(0);
        assert_eq!(remove(&mut db, alice, cluster)?.get::<_, Uuid>(0), removal);
        let c = db.query_one(
            "SELECT generation,desired_state,observed_state FROM vmotter.vks_clusters WHERE id=$1",
            &[&cluster],
        )?;
        assert_eq!(c.get::<_, i64>(0), 2);
        assert_eq!(c.get::<_, String>(1), "absent");
        assert_eq!(c.get::<_, String>(2), "retiring");
        let drain_targets = |db: &mut postgres::Client| {
            db.query("SELECT host(management_address) FROM vmotter.vks_api_drain_targets WHERE operation_id=$1",
                &[&removal])
        };
        assert!(drain_targets(&mut db)?.is_empty());
        db.execute("UPDATE vmotter.vks_cluster_operations SET created_at=now()-interval '66 seconds' WHERE id=$1",
            &[&removal])?;
        let address: std::net::Ipv4Addr = drain_targets(&mut db)?[0].get::<_,String>(0).parse()?;
        let edge_generation: i64 = db.query_one("SELECT generation FROM vmotter.edge_policy WHERE id",&[])?.get(0);
        let drained_at = |db: &mut postgres::Client| {
            db.query_one("SELECT api_drained_at IS NOT NULL FROM vmotter.vks_cluster_operations WHERE id=$1",
                &[&removal]).map(|row| row.get::<_,bool>(0))
        };
        let report = |op, ip| [(op,std::net::SocketAddrV4::new(ip,6443))].into();
        super::super::edge_routes::record_managed_api_drains(edge_generation-1,&report(removal,address))?;
        super::super::edge_routes::record_managed_api_drains(edge_generation,&report(removal,"10.0.0.254".parse()?))?;
        super::super::edge_routes::record_managed_api_drains(edge_generation,&report(Uuid::new_v4(),address))?;
        assert!(!drained_at(&mut db)?);
        super::super::edge_routes::record_managed_api_drains(edge_generation,&report(removal,address))?;
        assert!(drained_at(&mut db)?);

        let credential_work = |db: &mut postgres::Client| -> anyhow::Result<Option<Value>> {
            Ok(db.query_opt("SELECT work FROM vmotter.vks_credential_retirement_work WHERE deletion_id=$1",
                &[&removal])?.map(|row| row.get(0)))
        };
        assert!(credential_work(&mut db)?.is_none(), "quarantined host must not be called");
        db.execute("UPDATE vmotter.vks_control_plane_hosts SET state='eligible',revision=2,
            verified_by=$2,verified_at=now(),verification_reference='test fixture' WHERE id=$1",&[&hosts[1],&alice])?;
        db.execute("UPDATE vmotter.vks_cluster_operations SET attempts=1 WHERE id=$1",&[&operation])?;
        db.execute("UPDATE vmotter.vks_cluster_operations SET api_drained_at=now()-interval '1 minute' WHERE id=$1",&[&removal])?;
        assert!(credential_work(&mut db)?.is_none(), "expired Edge evidence must not dispatch");
        super::super::edge_routes::record_managed_api_drains(edge_generation,&report(removal,address))?;
        let work = credential_work(&mut db)?.expect("fresh evidence and unchanged host permit credential retirement");
        assert_eq!(work["operation_id"], operation.to_string());
        assert_eq!(work["retire_credentials"]["deletion_id"], removal.to_string());

        use std::os::unix::fs::PermissionsExt;
        let helper_dir = tempfile::tempdir()?;
        let helper = helper_dir.path().join("retire-credentials");
        let settings: crate::vks::managed_execution::Settings = serde_json::from_value(json!({"helper":helper}))?;
        let mut receipt = work.clone();
        receipt["outcome"] = json!("complete");
        receipt["ca_fingerprint"] = work["retire_credentials"]["ca_fingerprint"].clone();
        let write_receipt = |receipt: &Value| -> anyhow::Result<()> {
            std::fs::write(&helper, format!("#!/bin/sh\ncat >/dev/null\ncat <<'EOF'\n{receipt}\nEOF\n"))?;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700))?;
            Ok(())
        };
        let credential = Uuid::new_v4();
        db.execute("INSERT INTO vmotter.vks_api_credentials(id,cluster_id,project_id,principal_id,cluster_generation,role)
            VALUES ($1,$2,'alice',$3,1,'viewer')",&[&credential,&cluster,&alice])?;
        let credential_state = |db: &mut postgres::Client| -> anyhow::Result<String> {
            Ok(db.query_one("SELECT state FROM vmotter.vks_api_credentials WHERE id=$1",&[&credential])?.get(0))
        };
        let mut wrong = receipt.clone();
        wrong["retire_credentials"]["generation"] = json!(3);
        write_receipt(&wrong)?;
        http.block_on(super::super::vks_retirement::cluster_preflight(settings.clone()))?;
        assert_eq!(credential_state(&mut db)?, "requested");
        db.execute("UPDATE vmotter.vks_cluster_operations SET retry_after=now() WHERE id=$1",&[&removal])?;
        write_receipt(&receipt)?;
        http.block_on(super::super::vks_retirement::cluster_preflight(settings.clone()))?;
        assert_eq!(credential_state(&mut db)?, "revoked");
        assert!(credential_work(&mut db)?.is_none());
        assert!(db.query_one("SELECT credentials_retired_at IS NOT NULL FROM vmotter.vks_cluster_operations WHERE id=$1",
            &[&removal])?.get::<_,bool>(0));
        let backup_work: Value = db.query_one(
            "SELECT work FROM vmotter.vks_retirement_preflight_work WHERE deletion_id=$1",&[&removal])?.get(0);
        assert_eq!(backup_work["backup"]["deletion_id"],removal.to_string());
        let mut backup_receipt = backup_work.clone();
        backup_receipt["outcome"] = json!("complete");
        backup_receipt["ca_fingerprint"] = backup_work["backup"]["ca_fingerprint"].clone();
        let saved_backup = |db: &mut postgres::Client| -> anyhow::Result<Option<Value>> {
            Ok(db.query_one("SELECT backup_evidence FROM vmotter.vks_cluster_operations WHERE id=$1",&[&removal])?.get(0))
        };
        write_receipt(&backup_receipt)?;
        db.execute("UPDATE vmotter.vks_cluster_operations SET retry_after=now() WHERE id=$1",&[&removal])?;
        http.block_on(super::super::vks_retirement::cluster_preflight(settings.clone()))?;
        assert!(saved_backup(&mut db)?.is_none());
        let evidence = json!({"bytes":16384,"revision":31,"sha256":"a".repeat(64)});
        backup_receipt["backup_evidence"] = evidence.clone();
        write_receipt(&backup_receipt)?;
        db.execute("UPDATE vmotter.vks_cluster_operations SET retry_after=now() WHERE id=$1",&[&removal])?;
        http.block_on(super::super::vks_retirement::cluster_preflight(settings))?;
        assert_eq!(saved_backup(&mut db)?,Some(evidence));
        assert_eq!(db.query_one("SELECT count(*) FROM vmotter.vks_quota_claims WHERE cluster_id=$1 AND state='reclaiming'",
            &[&cluster])?.get::<_,i64>(0),6);
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_control_plane_reservations WHERE cluster_id=$1",
                &[&cluster]
            )?
            .get::<_, i64>(0),
            1
        );
        Ok(())
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn managed_worker_reservations_share_budget_and_ipam_without_legacy_jobs() -> anyhow::Result<()>
    {
        worker_reclamation(false,true,false,false)
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn managed_cluster_deletion_waits_for_backup_and_worker_reclamation() -> anyhow::Result<()> {
        worker_reclamation(true,true,false,false)
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn worker_that_never_started_joining_still_requires_edge_drain() -> anyhow::Result<()> {
        worker_reclamation(false,false,false,false)
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn failed_worker_requires_host_absence_and_edge_withdrawal_before_release() -> anyhow::Result<()> {
        worker_reclamation(false,false,true,false)
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn internal_master_vm_waits_for_edge_drain_and_address_withdrawal() -> anyhow::Result<()> {
        worker_reclamation(true,true,false,true)
    }

    struct Fixture {
        db: postgres::Client,
        user: Uuid,
        cluster: Uuid,
        template: Uuid,
        subnet: Uuid,
        zone: Uuid,
    }

    fn node_fixture() -> anyhow::Result<Fixture> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('alice','alice'),('other','other');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('alice','test');
             INSERT INTO vmotter.project_members(project_id,user_id,role)
             SELECT 'alice',id,'operator' FROM vmotter.users WHERE username='alice';
             INSERT INTO vmotter.network_regions(name) VALUES ('lab');
             INSERT INTO vmotter.network_zones(region_id,name)
             SELECT r.id,n FROM vmotter.network_regions r CROSS JOIN (VALUES ('a'),('b')) x(n);
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
             SELECT 'alice',id,'vpc' FROM vmotter.network_regions;
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
             SELECT v.id,z.id,z.region_id,z.name,
                CASE WHEN z.name='a' THEN '172.30.1.0/29'::cidr ELSE '172.30.2.0/29'::cidr END,
                CASE WHEN z.name='a' THEN 4101 ELSE 4102 END
             FROM vmotter.network_zones z JOIN vmotter.vpcs v USING(region_id);
             INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state,observed_state)
             SELECT 'managed','test',v.project_id,u.id,v.region_id,v.id,'1.38.0','present','ready'
             FROM vmotter.vpcs v CROSS JOIN vmotter.users u WHERE u.username='alice';
             INSERT INTO vmotter.vks_worker_releases(id,image,image_sha256,kubernetes_version)
             VALUES ('standard','worker',repeat('a',64),'1.38.0');
             INSERT INTO vmotter.instance_templates(id,name,image,vcpus,memory_mib)
             VALUES (gen_random_uuid(),'standard','worker',2,2048);
             INSERT INTO vmotter.project_compute_quotas(project_id,vm_limit) VALUES ('alice',2);",
        )?;
        let (user, cluster, template, subnet, zone) = db
            .query_one(
                "SELECT c.owner_user_id,c.id,t.id,s.id,s.zone_id FROM vmotter.vks_clusters c
             JOIN vmotter.subnets s ON s.vpc_id=c.vpc_id
             JOIN vmotter.instance_templates t ON t.name='standard' WHERE s.name='a'",
                &[],
            )
            .map(|r| {
                (
                    r.get::<_, Uuid>(0),
                    r.get::<_, Uuid>(1),
                    r.get::<_, Uuid>(2),
                    r.get::<_, Uuid>(3),
                    r.get::<_, Uuid>(4),
                )
            })?;
        Ok(Fixture {
            db,
            user,
            cluster,
            template,
            subnet,
            zone,
        })
    }

    fn reserve_external_master(db: &mut postgres::Client) -> anyhow::Result<()> {
        db.batch_execute(
            "WITH host AS (
                INSERT INTO vmotter.vks_control_plane_hosts
                    (machine_id,management_address,host_key_fingerprint,region_id,zone_id,kubernetes_version,registered_by)
                SELECT gen_random_uuid(),'10.200.0.1','SHA256:' || repeat('a',43),
                       z.region_id,z.id,c.kubernetes_version,c.owner_user_id
                FROM vmotter.network_zones z CROSS JOIN vmotter.vks_clusters c
                WHERE z.name='b' AND c.kind='managed' RETURNING id
            ) INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
              SELECT c.id,h.id FROM vmotter.vks_clusters c CROSS JOIN host h WHERE c.kind='managed';
              SELECT vmotter.reserve_vks_control_plane_quota(id) FROM vmotter.vks_clusters WHERE kind='managed';",
        )?;
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn node_requests_are_atomic_scoped_and_retire_only_the_selected_node() -> anyhow::Result<()> {
        let Fixture {
            mut db,
            user,
            cluster,
            template,
            subnet,
            ..
        } = node_fixture()?;
        reserve_external_master(&mut db)?;
        let add = |db: &mut postgres::Client, actor: Uuid, request: Uuid, count: i32| {
            db.query_one(
                "SELECT added FROM vmotter.allocate_vks_nodes($1,'alice',$2,NULL,$3,'standard',$4,1,$5,NULL,$6,ARRAY['worker'])",
                &[&actor,&cluster,&subnet,&template,&count,&request],
            ).map(|row| row.get::<_,Vec<Uuid>>(0))
        };
        let runtime = tokio::runtime::Runtime::new()?;
        let nodes = |project: &str| {
            runtime.block_on(super::super::vks_workers::list_nodes(
                Path(cluster),
                Extension(auth::ProjectScope(project.into())),
                Some(Extension(auth::Principal(user))),
            ))
        };
        let code = |error: postgres::Error| error.code().unwrap().code().to_owned();
        assert_eq!(nodes("alice").unwrap().0["nodes"], json!([]));
        assert_eq!(nodes("other").unwrap_err().0, StatusCode::NOT_FOUND);
        let request = Uuid::new_v4();
        assert_eq!(
            code(add(&mut db, Uuid::new_v4(), request, 1).unwrap_err()),
            "42501"
        );
        assert_eq!(code(add(&mut db, user, request, 0).unwrap_err()), "22023");
        assert_eq!(code(add(&mut db, user, request, 63).unwrap_err()), "P7405");
        let first = std::thread::scope(|scope| {
            let concurrent = scope
                .spawn(|| add(&mut crate::storage::connect().unwrap(), user, request, 1).unwrap());
            let ids = add(&mut db, user, request, 1).unwrap();
            assert_eq!(concurrent.join().unwrap(), ids);
            assert_eq!(ids.len(), 1);
            ids[0]
        });
        assert_eq!(code(add(&mut db, user, request, 2).unwrap_err()), "P7402");
        let second = add(&mut db, user, Uuid::new_v4(), 1)?[0];
        assert_ne!(first, second);
        crate::storage::initialize()?;
        assert_eq!(
            code(add(&mut db, user, Uuid::new_v4(), 1).unwrap_err()),
            "P7401"
        );
        let Json(inventory) = nodes("alice").unwrap();
        let items = inventory["nodes"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], format!("w-{}", first.simple()));
        assert_eq!(items[0]["zone"], "a");
        assert_ne!(items[0]["private_ip"], items[1]["private_ip"]);
        assert_eq!(items[0]["state"], "awaiting_host");
        assert_eq!(inventory["updates"].as_array().unwrap().len(), 1);
        assert_eq!(
            inventory["updates"][0]["node_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(!inventory.to_string().contains("group_id"));
        let uid = Uuid::new_v4();
        db.execute(
            "UPDATE vmotter.vks_worker_reservations SET state='ready',node_uid=$2 WHERE id=$1",
            &[&second, &uid],
        )?;
        let status = || nodes("alice").unwrap().0["nodes"][1]["state"].clone();
        assert_eq!(status(), "unknown");
        db.execute(
            "INSERT INTO vmotter.vks_node_observations VALUES ($1,1,now(),$2)",
            &[&cluster, &json!([{"uid":uid,"master":true,"ready":true}])],
        )?;
        assert_eq!(status(), "not_ready");
        db.execute(
            "UPDATE vmotter.vks_node_observations SET nodes=$1",
            &[&json!([{"uid":uid,"master":false,"ready":true}])],
        )?;
        assert_eq!(status(), "ready");
        let monitor =
            |db: &mut postgres::Client, region: Option<String>| -> anyhow::Result<Value> {
                Ok(db
                    .query_one(
                        include_str!(concat!(env!("OUT_DIR"), "/vks_monitor_clusters.sql")),
                        &[&region],
                    )?
                    .get(0))
            };
        let summary = monitor(&mut db, None)?;
        assert_eq!(summary[0]["id"], cluster.to_string());
        assert_eq!(summary[0]["ready"], 1);
        assert_eq!(summary[0]["target"], 2);
        assert_eq!(
            monitor(&mut db, Some(Uuid::new_v4().to_string()))?,
            json!([])
        );
        db.execute("UPDATE vmotter.vks_node_observations SET generation=2", &[])?;
        assert_eq!(status(), "unknown");
        db.execute("UPDATE vmotter.vks_node_observations SET generation=1,checked_at=now()-interval '91 seconds'",&[])?;
        assert_eq!(status(), "unknown");
        assert!(monitor(&mut db, None)?[0]["ready"].is_null());
        let remove = |db: &mut postgres::Client, node: Uuid| {
            db.query_one(
            "SELECT revision FROM vmotter.retire_vks_nodes($1,'alice',$2,NULL,NULL,NULL,NULL,NULL,$3)",
            &[&user,&cluster,&node],
        ).map(|r|r.get::<_,i64>(0))
        };
        assert_eq!(code(remove(&mut db, Uuid::new_v4()).unwrap_err()), "P7404");
        let revision = remove(&mut db, second)?;
        assert_eq!(remove(&mut db, second)?, revision);
        let Json(after) = nodes("alice").unwrap();
        assert_eq!(after["nodes"][0]["id"], first.to_string());
        assert_eq!(after["nodes"][0]["state"], "awaiting_host");
        assert_eq!(after["nodes"][1]["state"], "reclaiming");
        assert_eq!(add(&mut db, user, request, 1)?, vec![first]);
        remove(&mut db, first)?;
        assert!(db.query_one("SELECT desired_count=0 AND retirement_requested_at IS NOT NULL FROM vmotter.vks_worker_groups",&[])?.get::<_,bool>(0));
        Ok(())
    }

    fn worker_reclamation(
        delete_cluster: bool,
        joined: bool,
        failed_vm: bool,
        internal_master: bool,
    ) -> anyhow::Result<()> {
        let Fixture {
            mut db,
            user,
            cluster,
            template,
            subnet,
            zone,
        } = node_fixture()?;
        if failed_vm {
            reserve_external_master(&mut db)?;
        }
        let request = |db: &mut postgres::Client, desired: i32, revision: Option<i64>| {
            db.query_one(
            "SELECT * FROM vmotter.reserve_vks_worker_group($1,'alice',$2,'worker',$3,'standard',$4,1,$5,$6)",
            &[&user,&cluster,&subnet,&template,&desired,&revision],
        )
        };
        let db_code = |err: postgres::Error| err.code().unwrap().code().to_owned();
        db.execute(
            "INSERT INTO vmotter.vks_quota_policies(scope,target,maximum) VALUES ('zone',$1,0)",
            &[&zone.to_string()],
        )?;
        assert_eq!(db_code(request(&mut db, 3, None).unwrap_err()), "P7401");
        assert_eq!(
            db.query_one("SELECT count(*) FROM vmotter.network_ports", &[])?
                .get::<_, i64>(0),
            0
        );

        let row = request(&mut db, 1, None)?;
        assert_eq!(db.query_one("SELECT count(*) FROM vmotter.vks_quota_claims WHERE scope='zone' AND target=$1", &[&zone.to_string()])?
            .get::<_, i64>(0), 0);
        assert_eq!(db.query_one("SELECT zone_id FROM vmotter.vks_cluster_placements WHERE cluster_id=$1 AND zone_id=$2", &[&cluster,&zone])?
            .get::<_, Uuid>(0), zone);
        let group: Uuid = row.get(0);
        assert_eq!(row.get::<_, i64>(1), 1);
        let row = request(&mut db, 2, Some(1))?;
        assert_eq!(row.get::<_, Uuid>(0), group);
        assert_eq!(row.get::<_, i64>(1), 2);
        let row = request(&mut db, 2, Some(1))?;
        assert_eq!(row.get::<_, i64>(1), 2);
        assert_eq!(db_code(request(&mut db, 1, Some(2)).unwrap_err()), "P7402");

        let mut ordinary = db.transaction()?;
        assert!(
            crate::compute::quota::reserve(
                &mut ordinary,
                "alice",
                Uuid::new_v4(),
                VmSize::default()
            )
            .unwrap_err()
            .is::<crate::compute::quota::Exceeded>()
        );
        ordinary.rollback()?;
        assert_eq!(
            db.query_one("SELECT count(*) FROM vmotter.jobs", &[])?
                .get::<_, i64>(0),
            0
        );
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_worker_reservations WHERE group_id=$1",
                &[&group]
            )?
            .get::<_, i64>(0),
            2
        );
        assert_eq!(
            db.query_one(
                "SELECT count(DISTINCT address) FROM vmotter.network_ports",
                &[]
            )?
            .get::<_, i64>(0),
            2
        );
        let err = db
            .execute("UPDATE vmotter.network_ports SET released_at=now()", &[])
            .unwrap_err();
        assert_eq!(err.code(), Some(&SqlState::CHECK_VIOLATION));

        db.execute(
            "UPDATE vmotter.project_compute_quotas SET vm_limit=10 WHERE project_id='alice'",
            &[],
        )?;
        assert_eq!(db_code(request(&mut db, 6, Some(2)).unwrap_err()), "P7403");
        let runtime = tokio::runtime::Runtime::new()?;
        let listed = runtime
            .block_on(list_worker_groups(
                Path(cluster),
                Extension(auth::ProjectScope("alice".into())),
                Some(Extension(auth::Principal(user))),
            ))
            .unwrap()
            .0;
        assert_eq!(listed.len(), 1);
        let image: String = db.query_one("SELECT image FROM vmotter.instance_templates WHERE id=$1",&[&template])?.get(0);
        let images = json!({subnet.to_string():[image]});
        let options: Value = db.query_one(super::super::vks_workers::NODE_OPTIONS_SQL,
            &[&cluster,&"alice",&user,&images])?.get(0);
        assert_eq!(options["subnets"].as_array().unwrap().len(), 1);
        assert_eq!(options["profiles"][0]["template_id"], template.to_string());
        assert_eq!(options["profiles"][0]["subnet_ids"][0], subnet.to_string());
        assert!(db.query_opt(super::super::vks_workers::NODE_OPTIONS_SQL,
            &[&cluster,&"other",&user,&images])?.is_none());
        let unavailable: Value = db.query_one(
            super::super::vks_workers::NODE_OPTIONS_SQL,
            &[&cluster, &"alice", &user, &json!({subnet.to_string(): ["another-image"]})],
        )?.get(0);
        assert_eq!(unavailable["subnets"], json!([]));
        assert_eq!(unavailable["profiles"], json!([]));
        let inventory = runtime.block_on(admin_inventory(Query(InventoryQuery {
            history:false,search:Some("ALI".into()),after:None,
        }))).unwrap().0;
        assert_eq!(inventory["items"][0]["desired_workers"],2);
        assert_eq!(inventory["items"][0]["reserved_workers"],2);
        assert_eq!(inventory["items"][0]["provisioned_workers"],0);
        assert_eq!(inventory["items"][0]["active_groups"],1);
        assert_eq!(inventory["items"][0]["recorded_ready"],0);
        assert!(inventory["items"][0]["confirmed_ready"].is_null());
        assert!(listed[0]["confirmed_ready"].is_null());
        db.execute(
            "INSERT INTO vmotter.vks_node_observations(cluster_id,generation,checked_at,nodes) VALUES ($1,1,now(),'[]')",
            &[&cluster],
        )?;
        let fresh = runtime.block_on(list_worker_groups(
            Path(cluster), Extension(auth::ProjectScope("alice".into())), Some(Extension(auth::Principal(user))),
        )).unwrap().0;
        assert_eq!(fresh[0]["confirmed_ready"],0);
        db.execute(
            "UPDATE vmotter.vks_node_observations SET checked_at=now()-interval '91 seconds' WHERE cluster_id=$1",
            &[&cluster],
        )?;
        let stale = runtime.block_on(admin_inventory(Query(InventoryQuery {history:false,search:None,after:None}))).unwrap().0;
        assert!(stale["items"][0]["confirmed_ready"].is_null());
        assert_eq!(listed[0]["template_id"], template.to_string());
        assert_eq!(listed[0]["desired"], 2);
        assert_eq!(listed[0]["awaiting_host"], 2);
        assert_eq!(listed[0]["ready"], 0);
        let outside = runtime.block_on(list_worker_groups(
            Path(cluster),
            Extension(auth::ProjectScope("other".into())),
            Some(Extension(auth::Principal(user))),
        ));
        assert_eq!(outside.unwrap_err().0, StatusCode::NOT_FOUND);
        db.execute(
            "INSERT INTO vmotter.fleet_sites(zone_id,name) SELECT id,name FROM vmotter.network_zones", &[],
        )?;
        db.execute(
            "INSERT INTO vmotter.fleet_hosts(worker_name,site_id) SELECT name,id FROM vmotter.fleet_sites", &[],
        )?;
        let reservation: Uuid = db.query_one(
            "SELECT id FROM vmotter.vks_worker_reservations WHERE group_id=$1 ORDER BY id LIMIT 1",
            &[&group],
        )?.get(0);
        let place = |db: &mut postgres::Client, worker: &str| -> anyhow::Result<Option<Uuid>> {
            let (private, public) = crate::dns::new_labels();
            Ok(db
                .query_one(
                    "SELECT vmotter.materialize_vks_worker($1,$2,$3,$4)",
                    &[&reservation, &worker, &private, &public],
                )?
                .get(0))
        };
        assert_eq!(place(&mut db, "b")?, None);
        assert_eq!(place(&mut db, "a")?, Some(reservation));
        assert_eq!(place(&mut db, "a")?, None);
        let allocations = crate::compute::quota::usage(&mut db, "alice")?;
        assert_eq!(serde_json::to_value(allocations)?["instances"], 2);
        assert!(jobs::get_in_project(reservation, "alice")?.is_none());
        assert!(jobs::get_by_request(reservation)?.is_none());
        let old_executor = db
            .execute(
                "UPDATE vmotter.jobs SET status='running' WHERE id=$1",
                &[&reservation],
            )
            .unwrap_err();
        assert_eq!(old_executor.code(), Some(&SqlState::CHECK_VIOLATION));
        assert!(jobs::claim_next(false)?.is_none());
        let claim = jobs::claim_next(true)?.unwrap();
        assert_eq!(claim.id, reservation);
        jobs::dispatch(claim, |_, job| {
            assert!(job.worker_release_id.is_none());
            assert!(job.worker_group_id.is_none());
            assert_eq!(job.managed_vks_worker_id, Some(reservation));
            if failed_vm {
                anyhow::bail!("fixture: VM creation failed before reservation");
            }
            Ok(json!({"id":Uuid::new_v4()}))
        })?;
        if failed_vm {
            let port: Uuid = db.query_one(
                "UPDATE vmotter.network_ports p SET edge_withdrawal_required=true
                 FROM vmotter.vks_worker_reservations r WHERE r.id=$1 AND p.id=r.port_id RETURNING p.id",
                &[&reservation],
            )?.get(0);
            db.query_one("SELECT * FROM vmotter.request_vks_worker_scale_in($1,'alice',$2,'worker',$3,0,2,true)",
                &[&user,&cluster,&group])?;
            let name = format!("w-{}", reservation.simple());
            {
                let mut tx = db.transaction()?;
                let vm = Uuid::new_v4();
                let tap = super::super::managed_network::tap(port);
                let mac: String = tx.query_one("SELECT mac::text FROM vmotter.network_ports WHERE id=$1",&[&port])?.get(0);
                let matched = |tx: &mut postgres::Transaction<'_>, mac: &str| -> anyhow::Result<bool> {
                    Ok(tx.query_one("SELECT vmotter.adopt_vks_failed_worker($1,'a',$2,1,$3,'vmo_test',$4,$5)",
                        &[&reservation,&name,&vm,&tap,&mac])?.get(0))
                };
                assert!(!matched(&mut tx,"02:00:00:00:00:01")?);
                assert!(matched(&mut tx,&mac)?);
                let adopted = tx.query_one(
                    "SELECT j.result->>'id',t.phase,r.join_may_have_started FROM vmotter.jobs j
                     JOIN vmotter.vks_worker_reservations r ON r.id=j.managed_vks_worker_id
                     JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id WHERE j.id=$1",
                    &[&reservation],
                )?;
                assert_eq!(adopted.get::<_,String>(0),vm.to_string());
                assert_eq!(adopted.get::<_,String>(1),"awaiting_drain");
                assert!(!adopted.get::<_,bool>(2));
                tx.rollback()?;
            }
            let acknowledge = |db: &mut postgres::Client, target: &str| -> anyhow::Result<bool> {
                Ok(db.query_one("SELECT vmotter.record_vks_vacant_worker($1,$2,$3,1)",
                    &[&reservation,&target,&name])?.get(0))
            };
            assert!(!acknowledge(&mut db,"wrong-host")?);
            assert!(acknowledge(&mut db,"a")?);
            assert!(!acknowledge(&mut db,"a")?);
            let status = |db: &mut postgres::Client| -> anyhow::Result<(String,bool)> {
                let row=db.query_one(
                    "SELECT t.phase,p.released_at IS NOT NULL FROM vmotter.vks_worker_retirements t
                     JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
                     JOIN vmotter.network_ports p ON p.id=r.port_id WHERE t.reservation_id=$1",
                    &[&reservation],
                )?;
                Ok((row.get(0),row.get(1)))
            };
            assert_eq!(status(&mut db)?,("awaiting_port".into(),false));
            db.execute("UPDATE vmotter.network_ports SET withdrawn_at=now()-interval '2 hours' WHERE id=$1",&[&port])?;
            crate::edge::report(serde_json::from_value(json!({"generation":0,"applied":true,
                "http_routes":0,"tcp_routes":0,"withdrawn":crate::edge::withdrawals(&[subnet].into())?
            }))?,false,false,None,&[subnet].into())?;
            db.query_one("SELECT vmotter.advance_vks_retirement_ledger()", &[])?;
            assert_eq!(status(&mut db)?,("released".into(),true));
            return Ok(());
        }
        assert_eq!(
            db.query_one(
                "SELECT state FROM vmotter.vks_worker_reservations WHERE id=$1",
                &[&reservation],
            )?
            .get::<_, String>(0),
            "joining"
        );
        assert!(!jobs::request_deletion(reservation, "alice")?);
        super::super::vks_worker_join::verify_saved_join(
            &mut db,
            reservation,
            cluster,
            subnet,
            user,
            joined,
        )?;
        db.execute("UPDATE vmotter.vks_worker_reservations SET join_may_have_started=false WHERE id=$1",&[&reservation])?;
        assert_eq!(db.query_one("SELECT join_may_have_started FROM vmotter.vks_worker_reservations WHERE id=$1",
            &[&reservation])?.get::<_,bool>(0),joined);
        if delete_cluster {
            let suffix = "web.example.net";
            let hostname = format!("vks-{}.{suffix}",cluster.simple());
            db.execute("UPDATE vmotter.vks_clusters SET web_hostname=$2 WHERE id=$1",&[&cluster,&hostname])?;
            let port = db.query_one(
                "SELECT p.id,host(p.address),p.mac::text,b.host_id,b.tap,b.node_uid,b.vm_id FROM vmotter.vks_worker_reservations r
                 JOIN vmotter.network_ports p ON p.id=r.port_id JOIN vmotter.network_port_bindings b ON b.port_id=p.id
                 WHERE r.id=$1",&[&reservation],
            )?;
            let port_id: Uuid = port.get(0);
            let now = crate::clock::epoch_seconds()?;
            crate::edge::report(serde_json::from_value(json!({
                "generation":0,"applied":true,"http_routes":0,"tcp_routes":0,
                "managed_leases":[{"subnet":subnet,"address":port.get::<_,String>(1),
                    "mac":port.get::<_,String>(2),"expires_at":now+120}]
            }))?,false,false,None,&[subnet].into())?;
            let proof = json!({
                "uid": port.get::<_, Uuid>(5),
                "vm_id": port.get::<_, Uuid>(6),
                "subnet_id": subnet,
            });
            let mut tx = db.transaction()?;
            let refreshed_subnets = super::super::vks_web::reconcile_gateway(
                &mut tx, cluster, 31872, &json!([proof, proof]), &[subnet],
            )?;
            assert_eq!(refreshed_subnets, std::collections::BTreeSet::from([subnet]));
            tx.commit()?;
            let settings: crate::vks::managed_execution::Settings = serde_json::from_value(json!({
                "helper":"/unused","api_suffix":"api.example.net","web_suffix":suffix,"worker_subnets":[subnet]
            }))?;
            assert!(super::super::vks_web::routes(&settings,now)?.0.is_empty(),"bridge evidence is required");
            let bridge = super::super::internal_network::compile_bridge_policy(
                &mut db,super::super::internal_network::BridgePolicyRequest {
                    overlay:Some(super::super::internal_network::OverlayWorker {
                        host_id:port.get(3),interface:"vmx_test".into(),gateway:true,vks_gateway:false,
                    }),
                    subnet_id:subnet,bridge:"vmo_test".into(),gateway_mac:Some("02:00:00:00:00:01".into()),
                    ports:[(port_id,port.get::<_,String>(4))].into(),gateway_node_port:None,
                },
            ).map_err(|(_,message)| anyhow::anyhow!(message))?;
            assert_eq!(bridge["gateway_ports"][0]["port"],31872);
            assert_eq!(bridge["ports"][0]["vks"],true);
            db.execute("UPDATE vmotter.vks_web_targets SET bridge_until=observed_until WHERE port_id=$1",&[&port_id])?;
            let (routes,approvals) = super::super::vks_web::routes(&settings,now)?;
            assert_eq!(routes.len(),1);
            assert_eq!(routes[0].hostname,hostname);
            assert_eq!(routes[0].targets[0].port(),31872);
            assert_eq!(approvals[&routes[0].targets[0]],subnet);
        }
        let scale = |db: &mut postgres::Client, group_ref, desired, rev, removing| {
            db.query_one("SELECT * FROM vmotter.request_vks_worker_scale_in($1,'alice',$2,'worker',$3,$4,$5,$6)",
                 &[&user,&cluster,&group_ref,&desired,&rev,&removing])
        };
        assert_eq!(
            db_code(scale(&mut db, Uuid::new_v4(), 1_i32, 2_i64, false).unwrap_err()),
            "P7402"
        );
        let port: Uuid = db.query_one("UPDATE vmotter.network_ports p SET edge_withdrawal_required=true
            FROM vmotter.vks_worker_reservations r WHERE r.port_id=p.id AND r.group_id=$1 AND r.state='awaiting_host'
            RETURNING p.id", &[&group])?.get(0);
        assert_eq!(
            scale(&mut db, group, 1_i32, 2_i64, false)?.get::<_, i64>(1),
            3
        );
        db.query_one("SELECT vmotter.advance_vks_retirement_ledger()", &[])?;
        assert_eq!(
            serde_json::to_value(crate::compute::quota::usage(&mut db, "alice")?)?["instances"],
            2
        );
        db.execute(
            "UPDATE vmotter.network_ports SET withdrawn_at=now()-interval '2 hours' WHERE id=$1",
            &[&port],
        )?;
        let offers = crate::edge::withdrawals(&[subnet].into())?;
        assert_eq!(offers.len(), 1);
        let report = vmotter_edge::Status {
            drained_kubernetes: Default::default(),
            generation: 0,
            applied: true,
            http_routes: 0,
            tcp_routes: 0,
            gateway_offer: None,
            route_offer: None,
            managed_leases: None,
            withdrawn: offers,
            drained_gateway_ports: Default::default(),
            edge_bytes: None,
            traffic: None,
            traffic_window: None,
        };
        crate::edge::report(report, false, false, None, &[subnet].into())?;
        db.query_one("SELECT vmotter.advance_vks_retirement_ledger()", &[])?;
        assert_eq!(
            serde_json::to_value(crate::compute::quota::usage(&mut db, "alice")?)?["instances"],
            1
        );
        assert_eq!(
            scale(&mut db, group, 0_i32, 3_i64, true)?.get::<_, i64>(1),
            4
        );
        db.query_one("SELECT vmotter.advance_vks_retirement_ledger()", &[])?;
        let row = db.query_one(
            "SELECT t.phase,r.state FROM vmotter.vks_worker_retirements t
             JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id WHERE r.id=$1",
            &[&reservation],
        )?;
        assert_eq!(row.get::<_, String>(0), "awaiting_drain");
        assert_eq!(row.get::<_, String>(1), if joined {"ready"} else {"joining"});
        assert!(
            db.query_one(
                "SELECT retired_at IS NULL FROM vmotter.vks_worker_groups WHERE id=$1",
                &[&group]
            )?
            .get::<_, bool>(0)
        );
        // Renew empty Gateway evidence before offering this worker for retirement.
        let (generation, _): (i64, _) = edge::policy()?;
        let now = crate::clock::epoch_seconds()?;
        let offer = crate::gateway_publication::offer(generation, now, &[], &[], false)?;
        let report = |generation, offer, drains| vmotter_edge::Status {
            drained_kubernetes: Default::default(),
            generation,
            applied: true,
            http_routes: 0,
            tcp_routes: 0,
            gateway_offer: Some(offer),
            route_offer: None,
            managed_leases: None,
            withdrawn: Vec::new(),
            drained_gateway_ports: drains,
            edge_bytes: None,
            traffic: None,
            traffic_window: None,
        };
        edge::report(
            report(generation, offer, Default::default()),
            false,
            false,
            None,
            &[subnet].into(),
        )?;
        let master_ready = |db: &mut postgres::Client| -> anyhow::Result<bool> {
            Ok(db.query_one("SELECT EXISTS (SELECT 1 FROM vmotter.vks_clusters_ready_for_master_retirement WHERE cluster_id=$1)",
                &[&cluster])?.get(0))
        };
        let retained = if delete_cluster {
            // Retiring a cluster must not sweep other resources on its subnet.
            let sibling: Uuid = db.query_one(
                "INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,
                         vpc_id,kubernetes_version,desired_state,observed_state)
                 SELECT kind,'sibling',project_id,owner_user_id,region_id,vpc_id,kubernetes_version,'present','ready'
                 FROM vmotter.vks_clusters WHERE id=$1 RETURNING id",
                &[&cluster],
            )?.get(0);
            let guest = Uuid::new_v4();
            let port: Uuid = db.query_one(
                "INSERT INTO vmotter.jobs(id,request_id,host,name,image,status,result,project_id,
                         network_port_id,private_dns_label,public_dns_label)
                 SELECT $1,$1,host,'ordinary','test','succeeded',jsonb_build_object('id',$1::uuid),
                        project_id,vmotter.reserve_vm_address($2,$1),'ordinary-in','ordinary-out'
                 FROM vmotter.jobs WHERE id=$3 RETURNING network_port_id",
                &[&guest, &subnet, &reservation],
            )?.get(0);
            let installed: Uuid = db.query_one(
                "SELECT id FROM vmotter.vks_cluster_operations WHERE cluster_id=$1 AND kind='create'",
                &[&cluster],
            )?.get(0);
            let deletion: Uuid = db.query_one("SELECT vmotter.request_vks_cluster_deletion($1,'alice',$2,1,'delete',$2,true)",
                &[&user,&cluster])?.get(0);
            db.execute("UPDATE vmotter.vks_cluster_operations SET credentials_retired_at=now() WHERE id=$1",&[&deletion])?;
            super::super::vks_retirement::advance_ledger()?;
            assert_eq!(
                db.query_one("SELECT deletion_state FROM vmotter.jobs WHERE id=$1",&[&reservation])?.get::<_,Option<String>>(0),
                None, "credential retirement alone cannot dispatch a worker"
            );
            db.execute("UPDATE vmotter.vks_cluster_operations
                SET backup_verified_at=now(),backup_evidence=jsonb_build_object('sha256',repeat('a',64),'bytes',10,'revision',1)
                WHERE id=$1",&[&deletion])?;
            let work = db.query_one(
                "SELECT installation_generation,generation,deletion_id FROM vmotter.vks_worker_retirement_scope WHERE cluster_id=$1",
                &[&cluster],
            )?;
            assert_eq!(work.get::<_,i64>(0),1);
            assert_eq!(work.get::<_,i64>(1),2);
            assert_eq!(work.get::<_,Uuid>(2),deletion);
            assert!(!master_ready(&mut db)?);
            let late_uid: Uuid = db.query_one(
                "UPDATE vmotter.network_port_bindings b SET node_uid=NULL,cluster_id=NULL
                 FROM vmotter.vks_worker_reservations r WHERE r.port_id=b.port_id AND r.id=$1 RETURNING r.node_uid",
                &[&reservation],
            )?.get(0);
            db.execute("UPDATE vmotter.vks_worker_reservations SET node_uid=NULL,join_token_id='abc123' WHERE id=$1",
                &[&reservation])?;
            db.execute("UPDATE vmotter.jobs SET worker_node_uid=NULL,worker_node_ready=false WHERE id=$1",&[&reservation])?;
            let observed: Value = db.query_one(
                "SELECT work FROM vmotter.vks_worker_retirement_observations WHERE reservation_id=$1",
                &[&reservation],
            )?.get(0);
            let record_late = |db: &mut postgres::Client, work: &Value, node: Option<Uuid>| -> anyhow::Result<bool> {
                Ok(db.query_one("SELECT vmotter.record_vks_retiring_node($1,$2,$3)",
                    &[&reservation,&work,&node])?.get(0))
            };
            assert!(!record_late(&mut db,&observed,None)?, "absence alone cannot authorize VM removal");
            super::super::vks_retirement::advance_ledger()?;
            assert!(jobs::claim_next(true)?.is_none());
            let mut stale = observed.clone();
            stale["retirement"]["cluster_deletion"]["generation"] = json!(1);
            assert!(!record_late(&mut db,&stale,Some(late_uid))?);
            assert!(record_late(&mut db,&observed,Some(late_uid))?);
            assert!(!record_late(&mut db,&observed,Some(Uuid::new_v4()))?);
            let context = super::super::vks_retirement::worker_context(&mut db,&jobs::get(reservation)?.unwrap())?;
            assert_eq!(context["operation_id"],installed.to_string());
            assert_eq!(context["retirement"]["cluster_deletion"]["id"],deletion.to_string());
            Some((sibling, guest, port))
        } else {
            None
        };
        super::super::vks_retirement::advance_ledger()?;
        assert!(
            jobs::claim_next(true)?.is_none(),
            "VM cannot be deleted before Edge validates the drain"
        );
        let (generation, _) = edge::policy()?;
        let drains = crate::gateway_publication::drains(generation)?;
        assert_eq!(drains.len(), 1);
        let drained_port = drains[0].port;
        let offer =
            crate::gateway_publication::offer(generation, now, &[], &[drained_port], false)?;
        edge::report(
            report(generation, offer, [drained_port].into()),
            false,
            false,
            None,
            &[subnet].into(),
        )?;
        assert!(
            jobs::claim_next(false)?.is_none(),
            "legacy queue must exclude managed retirement"
        );
        assert!(jobs::claim_next(true)?.is_some());
        if !joined {
            let context = super::super::vks_retirement::worker_context(&mut db,&jobs::get(reservation)?.unwrap())?;
            assert_eq!(context["retirement"]["never_joined"],true);
            assert!(context["retirement"]["node_uid"].is_null());
        }
        // Model a restart after the VM, Node and binding have been removed and
        // the port withdrawal recorded, with no usable live Edge drain report.
        db.execute(
            "UPDATE vmotter.vks_worker_retirements SET node_drained_at=now(),vm_removed_at=now(),node_removed_at=now()
                    WHERE reservation_id=$1",
            &[&reservation],
        )?;
        db.execute(
            "DELETE FROM vmotter.network_port_bindings WHERE port_id=$1",
            &[&drained_port],
        )?;
        db.execute(
            "UPDATE vmotter.network_ports SET withdrawn_at=now() WHERE id=$1",
            &[&drained_port],
        )?;
        db.execute("DELETE FROM vmotter.gateway_applied WHERE id", &[])?;
        let claim = jobs::claim_next(true)?.expect("resume after verified VM removal");
        jobs::dispatch_deletion(claim, |_| Ok(()))?;
        let r = db.query_one(
            "SELECT t.phase,r.state FROM vmotter.vks_worker_retirements t
             JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id WHERE r.id=$1",
            &[&reservation],
        )?;
        assert_eq!(r.get::<_, String>(0), "awaiting_port");
        assert_eq!(r.get::<_, String>(1), "reclaiming");
        if let Some((sibling, guest, port)) = retained {
            assert!(!master_ready(&mut db)?, "await port withdrawal before Master retirement");
            db.execute("UPDATE vmotter.network_ports SET withdrawn_at=now()-interval '2 hours',
                edge_withdrawal_required=true WHERE id=$1",&[&drained_port])?;
            let mut port_report = report(generation,offer,Default::default());
            port_report.gateway_offer = None;
            port_report.withdrawn = crate::edge::withdrawals(&[subnet].into())?;
            crate::edge::report(port_report,false,false,None,&[subnet].into())?;
            db.query_one("SELECT vmotter.advance_vks_retirement_ledger()", &[])?;
            assert!(master_ready(&mut db)?);
            let work: Value = db.query_one(
                "SELECT w.work FROM vmotter.vks_retirement_preflight_work w
                 JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id WHERE op.cluster_id=$1",
                &[&cluster],
            )?.get(0);
            let deletion = Uuid::parse_str(work["quarantine"]["deletion_id"].as_str().unwrap())?;
            let lease = Uuid::new_v4();
            db.execute("UPDATE vmotter.vks_cluster_operations SET lease_token=$2,lease_until=now()+interval '1 minute'
                WHERE id=$1",&[&deletion,&lease])?;
            let record = |db: &mut postgres::Client, token: Uuid, proof: &Value| -> anyhow::Result<bool> {
                Ok(db.query_one("SELECT vmotter.record_vks_master_quarantine($1,$2,$3)",
                    &[&deletion,&token,&proof])?.get(0))
            };
            let mut wrong = work.clone();
            wrong["quarantine"]["generation"] = json!(15);
            assert!(!record(&mut db,lease,&wrong)?);
            assert!(!record(&mut db,Uuid::new_v4(),&work)?);
            assert!(record(&mut db,lease,&work)?);
            assert!(!record(&mut db,lease,&work)?);
            let host = db.query_one(
                "SELECT h.state,h.revision,e.state,op.master_quarantined_at IS NOT NULL,c.observed_state
                 FROM vmotter.vks_control_plane_reservations r
                 JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
                 JOIN vmotter.vks_control_plane_host_events e ON e.host_id=h.id AND e.revision=h.revision
                 JOIN vmotter.vks_clusters c ON c.id=r.cluster_id
                 JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
                 WHERE c.id=$1",&[&cluster],
            )?;
            assert_eq!(host.get::<_,String>(0),"quarantined");
            assert_eq!(host.get::<_,i64>(1),2);
            assert_eq!(host.get::<_,String>(2),"quarantined");
            assert!(host.get::<_,bool>(3));
            assert_eq!(host.get::<_,String>(4),"retiring");
            if internal_master {
                return verify_internal_master_retirement(&mut db,cluster,zone,reservation,deletion);
            }
            let target = db.query_one(
                "SELECT host_id,machine_id,host_key_fingerprint FROM vmotter.vks_returnable_master_hosts WHERE cluster_id=$1",
                &[&cluster],
            )?;
            let id: Uuid = target.get(0);
            let old_machine: Uuid = target.get(1);
            let old_key: String = target.get(2);
            let new_machine = Uuid::new_v4();
            let new_key = format!("SHA256:{}", "d".repeat(43));
            let finalize = |db: &mut postgres::Client, revision, machine, key: &str| {
                db.query_one("SELECT vmotter.return_reimaged_vks_host($1,$2,$3,$4,$5,$6,'test reimage')",
                    &[&id,&revision,&deletion,&machine,&key,&user])
            };
            assert_eq!(db_code(finalize(&mut db,1_i64,new_machine,&new_key).unwrap_err()),"P7402");
            assert_eq!(db_code(finalize(&mut db,2_i64,old_machine,&new_key).unwrap_err()),"P7402");
            assert_eq!(db_code(finalize(&mut db,2_i64,new_machine,&old_key).unwrap_err()),"P7402");
            db.execute("INSERT INTO vmotter.vks_quota_claims(cluster_id,scope,target,state)
                VALUES ($1,'global','','reclaiming'), ($1,'zone',$2,'reclaiming')
                ON CONFLICT DO NOTHING",&[&cluster,&zone.to_string()])?;
            assert_eq!(finalize(&mut db,2_i64,new_machine,&new_key)?.get::<_,i64>(0),3);
            let returned = db.query_one(
                "SELECT h.state,h.machine_id,h.host_key_fingerprint,a.previous_machine_id,a.previous_host_key_fingerprint
                 FROM vmotter.vks_control_plane_hosts h JOIN vmotter.vks_control_plane_reimages a ON a.host_id=h.id
                 WHERE h.id=$1 AND a.operation_id=$2",&[&id,&deletion],
            )?;
            assert_eq!(returned.get::<_,String>(0),"eligible");
            assert_eq!(returned.get::<_,Uuid>(1),new_machine);
            assert_eq!(returned.get::<_,String>(2),new_key);
            assert_eq!(returned.get::<_,Uuid>(3),old_machine);
            assert_eq!(returned.get::<_,String>(4),old_key);
            assert!(db.query_one(
                "SELECT (c.observed_state='absent' AND op.state='succeeded')
                     AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.cluster_id=c.id)
                     AND NOT EXISTS (SELECT 1 FROM vmotter.vks_quota_claims q WHERE q.cluster_id=c.id)
                     AND NOT EXISTS (SELECT 1 FROM vmotter.vks_cluster_placements p WHERE p.cluster_id=c.id)
                 FROM vmotter.vks_clusters c JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id
                 WHERE c.id=$1 AND op.id=$2",&[&cluster,&deletion],
            )?.get::<_,bool>(0));
            assert!(db.query_one(
                "SELECT c.desired_state='present' AND c.observed_state='ready'
                    AND j.status='succeeded' AND j.deletion_state IS NULL
                    AND p.withdrawn_at IS NULL AND p.released_at IS NULL
                 FROM vmotter.vks_clusters c JOIN vmotter.vpcs v ON v.id=c.vpc_id
                 JOIN vmotter.subnets s ON s.vpc_id=v.id JOIN vmotter.network_ports p ON p.subnet_id=s.id
                 JOIN vmotter.jobs j ON j.network_port_id=p.id AND j.project_id=v.project_id
                 WHERE c.id=$1 AND j.id=$2 AND p.id=$3 AND s.id=$4",
                &[&sibling, &guest, &port, &subnet],
            )?.get::<_, bool>(0));
        }
        Ok(())
    }

    fn verify_internal_master_retirement(
        db: &mut postgres::Client, cluster: Uuid, zone: Uuid, worker: Uuid, deletion: Uuid,
    ) -> anyhow::Result<()> {
        let host: Uuid = db.query_one("SELECT host_id FROM vmotter.vks_control_plane_reservations WHERE cluster_id=$1",
            &[&cluster])?.get(0);
        let subnet: Uuid = db.query_one(
            "WITH vpc AS (INSERT INTO vmotter.vpcs(project_id,region_id,name)
                SELECT 'default',region_id,'master-test' FROM vmotter.network_zones WHERE id=$1 RETURNING id,region_id)
             INSERT INTO vmotter.subnets(vpc_id,region_id,zone_id,name,prefix,vni)
             SELECT id,region_id,$1,'master-test','10.22.0.0/24',4983 FROM vpc RETURNING id",&[&zone],
        )?.get(0);
        let vm = Uuid::new_v4();
        let job = Uuid::new_v4();
        let port: Uuid = db.query_one(
            "INSERT INTO vmotter.network_ports(request_id,subnet_id,address,mac,edge_withdrawal_required)
             SELECT $1,$2,management_address,'02:00:00:aa:01:00',true FROM vmotter.vks_control_plane_hosts
             WHERE id=$3 RETURNING id",&[&job,&subnet,&host],
        )?.get(0);
        let (private,public) = crate::dns::new_labels();
        db.execute(
            "INSERT INTO vmotter.jobs(id,request_id,host,name,image,status,result,internal_only,network_port_id,
                private_dns_label,public_dns_label)
             SELECT $1,$1,worker_name,'test-master','test','succeeded',jsonb_build_object('id',$2::uuid),true,$3,$5,$6
             FROM vmotter.fleet_hosts WHERE id=(SELECT fleet_host_id FROM vmotter.vks_worker_reservations WHERE id=$4)",
            &[&job,&vm,&port,&worker,&private,&public],
        )?;
        db.execute("INSERT INTO vmotter.network_port_bindings(port_id,host_id,vm_id,bridge,tap)
            SELECT $1,fleet_host_id,$2,'vmo_test','vmp_mastertest' FROM vmotter.vks_worker_reservations WHERE id=$3",
            &[&port,&vm,&worker])?;
        db.execute("UPDATE vmotter.vks_control_plane_hosts SET state='registered' WHERE id=$1",&[&host])?;
        assert!(db.query_one("SELECT vmotter.bind_vks_internal_master($1,$2)",&[&host,&job])?.get::<_,bool>(0));
        db.execute("UPDATE vmotter.vks_control_plane_hosts SET state='quarantined' WHERE id=$1",&[&host])?;
        assert!(!jobs::request_deletion(job,"default")?);
        let status = |db: &mut postgres::Client| -> anyhow::Result<Option<String>> {
            Ok(db.query_one("SELECT deletion_state FROM vmotter.jobs WHERE id=$1",&[&job])?.get(0))
        };
        super::super::vks_retirement::advance_ledger()?;
        assert_eq!(status(db)?, None);
        let (generation, _) = edge::policy()?;
        let now = crate::clock::epoch_seconds()?;
        let report = |generation, offer, drained: Vec<Uuid>| {
            serde_json::from_value(json!({"generation":generation,"applied":true,"http_routes":0,
                "tcp_routes":0,"gateway_offer":offer,"drained_gateway_ports":drained}))
        };
        let offer = crate::gateway_publication::offer(generation,now,&[],&[],false)?;
        crate::edge::report(report(generation,offer,Vec::new())?,false,false,None,&[subnet].into())?;
        super::super::vks_retirement::advance_ledger()?;
        assert_eq!(status(db)?.as_deref(),Some("queued"));
        assert!(jobs::claim_next(true)?.is_none());
        let (generation, _) = edge::policy()?;
        assert!(crate::gateway_publication::drains(generation)?.iter().any(|entry|entry.port==port));
        let offer = crate::gateway_publication::offer(generation,now,&[],&[port],false)?;
        crate::edge::report(report(generation,offer,vec![port])?,false,false,None,&[subnet].into())?;
        let claim = jobs::claim_next(true)?.expect("ready internal Master retirement");
        assert_eq!(claim.id,job);
        jobs::dispatch_deletion(claim, |_| Ok(()))?;
        assert!(!db.query_one("SELECT vmotter.finish_vks_internal_master_retirement($1)",&[&host])?.get::<_,bool>(0));
        db.execute("DELETE FROM vmotter.network_port_bindings WHERE port_id=$1",&[&port])?;
        db.execute("UPDATE vmotter.network_ports SET withdrawn_at=now()-interval '2 hours' WHERE id=$1",&[&port])?;
        crate::edge::report(serde_json::from_value(json!({"generation":generation,"applied":true,"http_routes":0,
            "tcp_routes":0,"withdrawn":crate::edge::withdrawals(&[subnet].into())?}))?,false,false,None,&[subnet].into())?;
        super::super::vks_retirement::advance_ledger()?;
        let row = db.query_one(
            "SELECT c.observed_state,op.state,h.retired_at IS NOT NULL,
                NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
             FROM vmotter.vks_clusters c JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id
             CROSS JOIN vmotter.vks_control_plane_hosts h WHERE c.id=$1 AND op.id=$2 AND h.id=$3",
            &[&cluster,&deletion,&host],
        )?;
        assert_eq!(row.get::<_,String>(0),"absent");
        assert_eq!(row.get::<_,String>(1),"succeeded");
        assert!(row.get::<_,bool>(2) && row.get::<_,bool>(3));
        Ok(())
    }
}
