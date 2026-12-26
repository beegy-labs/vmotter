use super::*;
use axum::Extension;
use serde_json::json;

pub(super) type Failure = (StatusCode, Json<Value>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScaleIn {
    group_id: Uuid,
    desired: i32,
    revision: i64,
    #[serde(default)]
    delete_group: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteCluster {
    generation: i64,
    confirm_cluster_id: Uuid,
    preserve_data: bool,
}

pub(super) async fn remove_node(
    State(app): State<App>,
    Path((cluster, node)): Path<(Uuid, Uuid)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<StatusCode, Failure> {
    let actor = verified_actor(&app, principal)?;
    task::spawn_blocking(move || {
        crate::storage::connect()
            .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "retirement_unavailable"))?
            .query_one(
                "SELECT * FROM vmotter.retire_vks_nodes($1,$2,$3,NULL,NULL,NULL,NULL,NULL,$4)",
                &[&actor, &project, &cluster, &node],
            )
            .map_err(map_error)?;
        Ok(StatusCode::ACCEPTED)
    })
    .await
    .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "retirement_unavailable"))?
}

pub(super) async fn scale_in(
    State(app): State<App>,
    Path((cluster, name)): Path<(Uuid, String)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<ScaleIn>,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let actor = verified_actor(&app, principal)?;
    task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE,"retirement_unavailable"))?;
        let row = db.query_one(
            "SELECT group_id,revision FROM vmotter.request_vks_worker_scale_in($1,$2,$3,$4,$5,$6,$7,$8)",
            &[&actor,&project,&cluster,&name,&input.group_id,&input.desired,&input.revision,&input.delete_group],
        ).map_err(map_error)?;
        let group: Uuid = row.get(0);
        let revision: i64 = row.get(1);
        Ok((StatusCode::ACCEPTED,Json(json!({"group_id":group,"revision":revision}))))
    }).await.map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE,"retirement_unavailable"))?
}

pub(super) async fn delete_cluster(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    headers: HeaderMap,
    Json(input): Json<DeleteCluster>,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let actor = verified_actor(&app, principal)?;
    let key = headers
        .get("idempotency-key")
        .and_then(|x| x.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid_idempotency_key"))?
        .to_owned();
    task::spawn_blocking(move || {
        let mut db = crate::storage::connect()
            .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "retirement_unavailable"))?;
        let row = db
            .query_one(
                "SELECT vmotter.request_vks_cluster_deletion($1,$2,$3,$4,$5,$6,$7)",
                &[
                    &actor,
                    &project,
                    &cluster,
                    &input.generation,
                    &key,
                    &input.confirm_cluster_id,
                    &input.preserve_data,
                ],
            )
            .map_err(map_error)?;
        let id: Uuid = row.get(0);
        Ok((StatusCode::ACCEPTED, Json(json!({"operation_id":id}))))
    })
    .await
    .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "retirement_unavailable"))?
}

pub(super) fn verified_actor(
    app: &App,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Uuid, Failure> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "managed_vks_operator_required",
        ));
    };
    if !app
        .config
        .managed_vks_executor
        .as_ref()
        .is_some_and(|s| s.accept_requests)
    {
        return Err(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "managed_vks_unavailable",
        ));
    }
    Ok(actor)
}

pub(super) fn failure(status: StatusCode, code: &str) -> Failure {
    (status, Json(json!({"code":code})))
}

fn map_error(error: postgres::Error) -> Failure {
    match error.code().map(postgres::error::SqlState::code) {
        Some("42501") => failure(StatusCode::FORBIDDEN, "managed_vks_operator_required"),
        Some("22023") => failure(StatusCode::BAD_REQUEST, "invalid_vks_retirement_request"),
        Some("P7402") => failure(StatusCode::CONFLICT, "vks_retirement_conflict"),
        Some("P7404") => failure(StatusCode::NOT_FOUND, "vks_node_not_found"),
        Some("P7403") => failure(StatusCode::CONFLICT, "managed_vks_unavailable"),
        _ => failure(StatusCode::SERVICE_UNAVAILABLE, "retirement_unavailable"),
    }
}

pub(super) fn advance_ledger() -> Result<()> {
    let mut db = crate::storage::connect()?;
    db.query_one("SELECT vmotter.advance_vks_retirement_ledger()", &[])?;
    advance_internal_master(&mut db)?;
    let mut tx = db.transaction()?;
    // Legacy retirement and VM deletion take the Edge policy lock first.
    let edge = tx.query_one(
        "SELECT generation,policy FROM vmotter.edge_policy WHERE id FOR UPDATE",
        &[],
    )?;
    let Some(target) = tx.query_opt(
        "SELECT t.reservation_id,j.id,j.result->>'id',host(p.address)
         FROM vmotter.vks_worker_retirements t
         JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
         JOIN vmotter.vks_clusters c ON c.id=t.cluster_id AND c.generation=t.cluster_generation
         JOIN vmotter.vks_worker_retirement_scope scope ON scope.cluster_id=c.id AND scope.generation=c.generation
         JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.project_id=r.project_id
         JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
         JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.host_id=r.fleet_host_id
              AND b.vm_id::text=j.result->>'id'
              AND ((b.node_uid=r.node_uid AND b.cluster_id=c.id::text)
                OR (r.node_uid IS NULL AND NOT r.join_may_have_started AND b.node_uid IS NULL AND b.cluster_id IS NULL))
         WHERE t.phase='awaiting_drain'
           AND NOT EXISTS (
              SELECT 1 FROM vmotter.vks_managed_worker_rollouts rollout
              WHERE rollout.victim=r.id AND rollout.state='draining'
                AND NOT EXISTS (
                  SELECT 1 FROM vmotter.vks_node_health n
                  WHERE n.id=rollout.replacement AND n.group_id=rollout.group_id
                    AND n.generation=rollout.generation AND n.confirmed_ready
                )
           )
           AND r.join_token_id IS NULL AND j.status='succeeded' AND j.deletion_state IS NULL
           AND p.released_at IS NULL AND p.withdrawn_at IS NULL
         ORDER BY t.edge_checked_at NULLS FIRST,t.requested_at,t.reservation_id
         LIMIT 1 FOR UPDATE OF t,r,c,j,p,b SKIP LOCKED",&[],
    )? else {
        tx.commit()?;
        return Ok(());
    };
    let reservation: Uuid = target.get(0);
    let job: Uuid = target.get(1);
    let vm: Uuid = target.get::<_, String>(2).parse()?;
    let address = target.get::<_, String>(3).parse()?;
    let policy: edge::Desired = serde_json::from_value(edge.get(1))?;
    let now = crate::clock::epoch_seconds()?;
    let block = if policy.references_vm(vm) {
        Some("worker_has_edge_route")
    } else if crate::gateway_publication::current(&mut tx, edge.get(0))?
        .is_none_or(|report| report.ensure_worker_unused(address, now).is_err())
    {
        Some("waiting_for_unused_address_report")
    } else {
        let generation = edge::retire_instance(&mut tx, vm, true)?;
        tx.query_one(
            "SELECT set_config('vmotter.vks_vm_dispatch',$1,true)",
            &[&job.to_string()],
        )?;
        tx.execute("UPDATE vmotter.jobs SET deletion_state='queued',deletion_edge_generation=$2 WHERE id=$1",
            &[&job,&generation])?;
        None
    };
    tx.execute("UPDATE vmotter.vks_worker_retirements SET edge_checked_at=now(),blocked_reason=$2 WHERE reservation_id=$1",
        &[&reservation,&block])?;
    tx.commit()?;
    Ok(())
}

fn advance_internal_master(db: &mut postgres::Client) -> Result<()> {
    if let Some(row) = db.query_opt(
        "SELECT host_id FROM vmotter.vks_internal_master_retirements
         WHERE deletion_state='deleted' AND released_at IS NOT NULL ORDER BY host_id LIMIT 1",
        &[],
    )? {
        db.query_one("SELECT vmotter.finish_vks_internal_master_retirement($1)",&[&row.get::<_,Uuid>(0)])?;
    }
    let mut tx = db.transaction()?;
    let edge = tx.query_one("SELECT generation,policy FROM vmotter.edge_policy WHERE id FOR UPDATE",&[])?;
    let row = tx.query_opt(
        "SELECT ready.host_id,ready.job_id,ready.vm_id,ready.address
         FROM vmotter.vks_internal_master_retirements ready
         JOIN vmotter.vks_internal_master_vms internal ON internal.host_id=ready.host_id
         JOIN vmotter.jobs j ON j.id=ready.job_id AND j.result->>'id'=ready.vm_id::text
         WHERE ready.deletion_state IS NULL OR ready.deletion_state='failed'
         ORDER BY internal.edge_checked_at NULLS FIRST, ready.host_id LIMIT 1 FOR UPDATE OF internal,j SKIP LOCKED",
        &[],
    )?;
    if let Some(row) = row {
        let host: Uuid = row.get(0);
        let job: Uuid = row.get(1);
        let vm: Uuid = row.get(2);
        let address = row.get::<_,String>(3).parse()?;
        let policy: edge::Desired = serde_json::from_value(edge.get(1))?;
        let now = crate::clock::epoch_seconds()?;
        if !policy.references_vm(vm)
            && crate::gateway_publication::current(&mut tx,edge.get(0))?.as_ref()
                .is_some_and(|report| report.ensure_worker_unused(address,now).is_ok())
        {
            let generation = edge::retire_instance(&mut tx,vm,true)?;
            tx.query_one("SELECT set_config('vmotter.vks_master_retirement',$1,true)",&[&job.to_string()])?;
            tx.execute("UPDATE vmotter.jobs SET deletion_state='queued',deletion_edge_generation=$2 WHERE id=$1",
                &[&job,&generation])?;
        }
        tx.execute("UPDATE vmotter.vks_internal_master_vms SET edge_checked_at=clock_timestamp() WHERE host_id=$1",&[&host])?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) async fn observe_retiring_worker(settings: &crate::vks::managed_execution::Settings) -> Result<()> {
    let claim = task::spawn_blocking(|| -> Result<_> {
        let mut db = crate::storage::connect()?;
        let row = db.query_opt(
            "WITH candidate AS (
                 SELECT w.reservation_id,w.work FROM vmotter.vks_worker_retirement_observations w
                 JOIN vmotter.vks_worker_retirements t USING(reservation_id)
                 JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
                 WHERE r.join_may_have_started
                   AND (w.node_checked_at IS NULL OR w.node_checked_at<clock_timestamp()-interval '60 seconds')
                 ORDER BY w.node_checked_at NULLS FIRST,w.requested_at,w.reservation_id
                 LIMIT 1 FOR UPDATE OF t SKIP LOCKED
             )
             UPDATE vmotter.vks_worker_retirements t SET node_checked_at=clock_timestamp(),
                 blocked_reason='worker_identity_pending'
             FROM candidate WHERE t.reservation_id=candidate.reservation_id
             RETURNING t.reservation_id,candidate.work",
            &[],
        )?;
        Ok(row.map(|row| (row.get::<_, Uuid>(0), row.get::<_, Value>(1))))
    }).await??;
    let Some((id, work)) = claim else {
        return Ok(());
    };
    let receipt: Value = tokio::time::timeout(
        Duration::from_secs(60), crate::vks::managed_execution::exchange(settings, &work),
    ).await??;
    if receipt["outcome"] != "complete" {
        return Ok(());
    }
    ensure!(
        receipt["ca_fingerprint"] == work["retirement"]["ca_fingerprint"]
            && receipt["worker_observation"] == work["retirement"]
            && ["operation_id","cluster_id","generation","machine_id","host_key_fingerprint","phase"]
                .iter().all(|key| receipt[*key] == work[*key]),
        "worker retirement observation does not match the approved request"
    );
    let node: Option<Uuid> = serde_json::from_value(
        receipt.get("observed_node_uid").context("missing Node observation")?.clone()
    )?;
    task::spawn_blocking(move || -> Result<()> {
        crate::storage::connect()?.query_one("SELECT vmotter.record_vks_retiring_node($1,$2,$3)",
            &[&id,&work,&node])?;
        Ok(())
    }).await??;
    Ok(())
}

pub(super) async fn inspect_failed_worker(config: &Config) -> Result<()> {
    let claim = task::spawn_blocking(|| -> Result<_> {
        let mut db = crate::storage::connect()?;
        let row = db.query_opt(
            "WITH candidate AS (
                 SELECT w.reservation_id,w.worker,w.worker_name,w.cluster_generation,w.port_id,w.subnet_id,w.mac
                 FROM vmotter.vks_vacant_worker_candidates w JOIN vmotter.vks_worker_retirements t USING(reservation_id)
                 WHERE w.node_checked_at IS NULL OR w.node_checked_at<clock_timestamp()-interval '60 seconds'
                 ORDER BY w.node_checked_at NULLS FIRST,w.reservation_id
                 LIMIT 1 FOR UPDATE OF t SKIP LOCKED
             )
             UPDATE vmotter.vks_worker_retirements t SET node_checked_at=clock_timestamp(),
                 blocked_reason='worker_storage_inspection_pending'
             FROM candidate WHERE t.reservation_id=candidate.reservation_id
             RETURNING t.reservation_id,candidate.worker,candidate.worker_name,candidate.cluster_generation,
                candidate.port_id,candidate.subnet_id,candidate.mac",
            &[],
        )?;
        Ok(row.map(|row| (row.get::<_,Uuid>(0),row.get::<_,String>(1),row.get::<_,String>(2),row.get::<_,i64>(3),
            row.get::<_,Uuid>(4),row.get::<_,Uuid>(5),row.get::<_,String>(6))))
    }).await??;
    let Some((id, worker_name, domain, generation, port, subnet, mac)) = claim else { return Ok(()) };
    let worker = config.workers.get(&worker_name).context("VKS worker host is unavailable for inspection")?;
    let storage = worker.storage.to_str().context("invalid VKS worker storage path")?;
    let bridge = config.managed_subnets.get(&subnet).filter(|profile| profile.worker==worker_name)
        .context("VKS worker subnet no longer belongs to its assigned host")?.bridge.clone();
    let tap = managed_network::tap(port);
    let output = worker_command(config,worker,&[
        "inspect-failed-vks-worker",&domain,"--storage",storage,"--bridge",&bridge,"--tap",&tap,"--mac",&mac,
    ],100).await?;
    let vm: Option<Uuid> = serde_json::from_slice(&output).context("read failed VKS worker inspection")?;
    task::spawn_blocking(move || -> Result<()> {
        let mut db = crate::storage::connect()?;
        if let Some(vm) = vm {
            db.query_one("SELECT vmotter.adopt_vks_failed_worker($1,$2,$3,$4,$5,$6,$7,$8)",
                &[&id,&worker_name,&domain,&generation,&vm,&bridge,&tap,&mac])?;
        } else {
            db.query_one("SELECT vmotter.record_vks_vacant_worker($1,$2,$3,$4)",
                &[&id,&worker_name,&domain,&generation])?;
        }
        Ok(())
    }).await??;
    Ok(())
}

pub(super) async fn cluster_preflight(settings: crate::vks::managed_execution::Settings) -> Result<()> {
    let claim = task::spawn_blocking(|| -> Result<_> {
        let mut db = crate::storage::connect()?;
        let row = db.query_opt(
            "WITH candidate AS (
                 SELECT op.id,w.work FROM vmotter.vks_cluster_operations op
                 JOIN vmotter.vks_retirement_preflight_work w ON w.deletion_id=op.id
                 WHERE op.retry_after<=clock_timestamp()
                   AND (op.lease_until IS NULL OR op.lease_until<=clock_timestamp())
                 ORDER BY op.retry_after,op.id LIMIT 1 FOR UPDATE OF op SKIP LOCKED
             )
             UPDATE vmotter.vks_cluster_operations op
             SET lease_token=gen_random_uuid(),lease_until=clock_timestamp()+interval '6 minutes'
             FROM candidate WHERE op.id=candidate.id RETURNING op.id,op.lease_token,candidate.work",
            &[],
        )?;
        Ok(row.map(|row| (row.get::<_, Uuid>(0), row.get::<_, Uuid>(1), row.get::<_, Value>(2))))
    }).await??;
    let Some((id, lease, work)) = claim else {
        return Ok(());
    };
    let response: Result<Value> = crate::vks::managed_execution::exchange(&settings, &work).await;
    let stage = if work.get("quarantine").is_some() {
        "quarantine"
    } else if work.get("backup").is_some() {
        "backup"
    } else {
        "retire_credentials"
    };
    let confirmed = response.as_ref().is_ok_and(|receipt| {
        receipt["outcome"] == "complete"
            && receipt["ca_fingerprint"] == work[stage]["ca_fingerprint"]
            && ["operation_id","cluster_id","generation","machine_id","host_key_fingerprint","phase",stage]
                .iter().all(|key| receipt[*key] == work[*key])
    });
    let backup = response.as_ref().ok().and_then(|receipt| receipt.get("backup_evidence"))
        .filter(|evidence| valid_backup_evidence(evidence)).cloned();
    let fenced = response.as_ref().is_ok_and(|receipt| {
        receipt["kubelet_masked"] == true && receipt["control_plane_stopped"] == true
    });
    task::spawn_blocking(move || -> Result<()> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let recorded = if confirmed && stage == "retire_credentials" {
            tx.query_opt(
                "UPDATE vmotter.vks_cluster_operations op
                 SET credentials_retired_at=clock_timestamp(),updated_at=clock_timestamp()
                 FROM vmotter.vks_retirement_preflight_work w
                 WHERE op.id=$1 AND op.lease_token=$2 AND op.lease_until>clock_timestamp()
                   AND w.deletion_id=op.id AND w.work=$3
                 RETURNING op.cluster_id,op.generation",
                &[&id,&lease,&work],
            )?
        } else {
            None
        };
        if let Some(row) = recorded {
            tx.execute(
                "UPDATE vmotter.vks_api_credentials SET state='revoked'
                 WHERE cluster_id=$1 AND cluster_generation<$2 AND state<>'revoked'",
                &[&row.get::<_, Uuid>(0),&row.get::<_, i64>(1)],
            )?;
        }
        if confirmed && stage == "backup" && let Some(evidence) = backup.as_ref() {
            tx.execute(
                "UPDATE vmotter.vks_cluster_operations op
                 SET backup_verified_at=clock_timestamp(),updated_at=clock_timestamp(),backup_evidence=$4
                 FROM vmotter.vks_retirement_preflight_work w
                 WHERE op.id=$1 AND op.lease_token=$2 AND op.lease_until>clock_timestamp()
                   AND w.deletion_id=op.id AND w.work=$3",
                &[&id,&lease,&work,evidence],
            )?;
        }
        if confirmed && stage == "quarantine" && fenced
            && backup.as_ref().is_some_and(|proof| Some(proof) == work.get("expected_backup"))
        {
            tx.query_one("SELECT vmotter.record_vks_master_quarantine($1,$2,$3)", &[&id,&lease,&work])?;
        }
        tx.execute(
            "UPDATE vmotter.vks_cluster_operations
             SET lease_token=NULL,lease_until=NULL,retry_after=clock_timestamp()+interval '30 seconds'
             WHERE id=$1 AND lease_token=$2",
            &[&id,&lease],
        )?;
        tx.commit()?;
        Ok(())
    }).await??;
    response.map(|_| ())
}

fn valid_backup_evidence(evidence: &Value) -> bool {
    evidence.as_object().is_some_and(|fields| fields.len() == 3)
        && evidence["revision"].as_i64().is_some_and(|revision| revision > 0)
        && evidence["bytes"].as_u64().is_some_and(|size| (1..=8 * 1024_u64.pow(3)).contains(&size))
        && evidence["sha256"].as_str().is_some_and(|digest| {
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

pub(super) fn worker_context(db: &mut postgres::Client, job: &Job) -> Result<Value> {
    let id = job
        .managed_vks_worker_id
        .context("missing managed VKS worker reservation")?;
    let expected_vm = instance_uuid(job).context("missing managed worker VM UUID")?;
    let row = db.query_opt(
        "SELECT jsonb_build_object(
            'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,'generation',scope.installation_generation,
            'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,'management_address',host(h.management_address),
            'host_key_fingerprint',h.host_key_fingerprint,'kubernetes_version',c.kubernetes_version,
            'host_revision',h.revision,'phase','verify','mode','apply','attempt',op.attempts),
            r.node_uid,g.subnet_id,c.control_plane_ca_fingerprint,t.node_drained_at IS NOT NULL,t.vm_removed_at IS NOT NULL,
            scope.deletion_id,scope.generation
         FROM vmotter.vks_worker_reservations r
         JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id AND t.phase='awaiting_drain'
         JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
         JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
             AND c.id=t.cluster_id AND c.generation=t.cluster_generation
         JOIN vmotter.vks_worker_retirement_scope scope ON scope.cluster_id=c.id AND scope.generation=c.generation
         JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=scope.installation_generation
             AND op.kind='create' AND op.state='succeeded'
         JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
         JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id AND h.state='eligible'
             AND h.revision=op.execution_host_revision
         JOIN vmotter.network_port_bindings b ON b.port_id=r.port_id AND b.host_id=r.fleet_host_id AND b.vm_id=$2
              AND ((b.node_uid=r.node_uid AND b.cluster_id=c.id::text)
                OR (r.node_uid IS NULL AND NOT r.join_may_have_started AND b.node_uid IS NULL AND b.cluster_id IS NULL))
         WHERE r.id=$1 AND r.join_token_id IS NULL",
        &[&id,&expected_vm],
    )?.context("managed worker or Node identity is no longer verified")?;
    let mut envelope: Value = row.get(0);
    let node_uid: Option<Uuid> = row.get(1);
    let subnet: Uuid = row.get(2);
    let ca: String = row
        .get::<_, Option<String>>(3)
        .context("managed Kubernetes CA unavailable")?;
    ensure!(
        job.worker_node_uid == node_uid.map(|uid| uid.to_string()),
        "managed worker Node UID changed"
    );
    envelope["retirement"] = json!({
        "node":job.name,"node_uid":node_uid,"vm_id":expected_vm,"subnet_id":subnet,"ca_fingerprint":ca,
    });
    if node_uid.is_none() {
        envelope["retirement"]["never_joined"] = json!(true);
    }
    if let Some(deletion) = row.get::<_, Option<Uuid>>(6) {
        envelope["retirement"]["cluster_deletion"] = json!({"id":deletion,"generation":row.get::<_,i64>(7)});
    }
    envelope["drained"] = json!(row.get::<_, bool>(4));
    envelope["vm_removed"] = json!(row.get::<_, bool>(5));
    Ok(envelope)
}

pub(super) fn worker_phase(
    app: &App,
    db: &mut postgres::Client,
    runtime: &runtime::Handle,
    job: &Job,
    action: &str,
) -> Result<()> {
    let settings = app
        .config
        .managed_vks_executor
        .as_ref()
        .context("managed VKS executor is unavailable")?;
    jobs::verify_ready_deletion(job.id)?;
    let mut work = worker_context(db, job)?;
    let state = work
        .as_object_mut()
        .context("missing managed worker identity")?;
    let drained = state
        .remove("drained")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let vm_removed = state
        .remove("vm_removed")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    ensure!(
        (action == "drain" && !vm_removed) || (action == "remove_node" && drained && vm_removed),
        "managed worker retirement phase has not been confirmed"
    );
    work["retirement"]["action"] = json!(action);
    let result: Value =
        runtime.block_on(crate::vks::managed_execution::exchange(settings, &work))?;
    ensure!(
        result["outcome"] == "complete"
            && result["retirement_action"] == action
            && result["retired_node_uid"] == work["retirement"]["node_uid"]
            && result["ca_fingerprint"] == work["retirement"]["ca_fingerprint"]
            && result["cluster_deletion"] == work["retirement"]["cluster_deletion"]
            && result["never_joined"] == work["retirement"]["never_joined"]
            && [
                "operation_id",
                "cluster_id",
                "generation",
                "machine_id",
                "host_key_fingerprint",
                "phase"
            ]
            .iter()
            .all(|key| result[*key] == work[*key]),
        "managed worker retirement requires verified Node and volume evidence"
    );
    // Recheck before marking a result from the external helper.
    let mut current = worker_context(db, job)?;
    let state = current
        .as_object_mut()
        .context("missing managed worker identity")?;
    state.remove("drained");
    state.remove("vm_removed");
    current["retirement"]["action"] = json!(action);
    ensure!(work == current, "managed worker changed during retirement");
    let sql = if action == "drain" {
        "UPDATE vmotter.vks_worker_retirements SET node_drained_at=now(),updated_at=now()
         WHERE reservation_id=$1 AND phase='awaiting_drain' AND vm_removed_at IS NULL"
    } else {
        "UPDATE vmotter.vks_worker_retirements SET node_removed_at=now(),updated_at=now()
         WHERE reservation_id=$1 AND phase='awaiting_drain' AND vm_removed_at IS NOT NULL"
    };
    ensure!(
        db.execute(sql, &[&job.managed_vks_worker_id])? == 1,
        "managed worker retirement phase changed"
    );
    Ok(())
}

pub(super) fn vm_removed(db: &mut postgres::Client, job: &Job) -> Result<bool> {
    Ok(worker_context(db, job)?["vm_removed"].as_bool() == Some(true))
}

pub(super) fn record_vm_removed(db: &mut postgres::Client, job: &Job) -> Result<()> {
    worker_context(db, job)?;
    ensure!(
        db.execute(
            "UPDATE vmotter.vks_worker_retirements SET vm_removed_at=now(),updated_at=now()
         WHERE reservation_id=$1 AND phase='awaiting_drain' AND node_drained_at IS NOT NULL",
            &[&job.managed_vks_worker_id],
        )? == 1,
        "managed worker was not drained before VM removal"
    );
    Ok(())
}
