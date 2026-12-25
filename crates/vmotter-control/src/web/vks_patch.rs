use super::*;
use axum::Extension;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PatchRequest {
    request_id: Uuid,
    version: String,
    run_at: i64,
}

fn supported_upgrade(source: &str, target: &str) -> bool {
    fn parse(value: &str) -> Option<(u16, u16, u16)> {
        let mut parts = value.split('.');
        let version = (
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        );
        (parts.next().is_none() && format!("{}.{}.{}", version.0, version.1, version.2) == value)
            .then_some(version)
    }
    matches!((parse(source),parse(target)), (Some((1,a,b)),Some((1,c,d))) if (a==c && d>b) || a.checked_add(1)==Some(c))
}

fn available_worker_images(app: &App) -> Value {
    let mut images = serde_json::Map::new();
    if let Some(settings) = &app.config.managed_vks_executor {
        for subnet in &settings.worker_subnets {
            let worker = app
                .config
                .managed_subnets
                .get(subnet)
                .and_then(|profile| app.config.workers.get(&profile.worker))
                .filter(|worker| worker.management_network.is_some());
            if let Some(worker) = worker {
                images.insert(
                    subnet.to_string(),
                    json!(worker.images.keys().collect::<Vec<_>>()),
                );
            }
        }
    }
    Value::Object(images)
}

pub(super) async fn schedule(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<PatchRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    if input.request_id.is_nil() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a nonempty maintenance request ID.",
        ));
    }
    if !app
        .config
        .managed_vks_executor
        .as_ref()
        .is_some_and(|s| s.accept_requests && s.control_plane_patches.contains(&input.version))
    {
        return Err((StatusCode::BAD_REQUEST, "The VKS patch is not approved."));
    }
    let images = available_worker_images(&app);
    task::spawn_blocking(move || -> Result<_,ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let row = tx.query_opt(
            "SELECT c.kubernetes_version,c.generation,h.id,h.revision
             FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3 AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.state='eligible'
             JOIN vmotter.vks_cluster_operations bootstrap ON bootstrap.cluster_id=c.id
                AND bootstrap.generation=c.generation AND bootstrap.kind='create' AND bootstrap.state='succeeded'
                AND bootstrap.execution_host_revision=h.revision
             WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed' AND c.owner_user_id=$3
                 AND c.desired_state='present' AND c.observed_state='ready' AND c.control_plane_ca_fingerprint IS NOT NULL
             FOR UPDATE OF c,h",
            &[&cluster,&project,&actor],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND,"The managed cluster is unavailable."))?;
        if let Some(prior) = tx.query_opt(
            "SELECT cluster_id=$2 AND actor_id=$3 AND target_version=$4
                AND run_at=to_timestamp($5::bigint::double precision)
             FROM vmotter.vks_control_plane_patches WHERE id=$1",
            &[&input.request_id,&cluster,&actor,&input.version,&input.run_at],
        ).map_err(internal)? {
            if !prior.get::<_,bool>(0) {
                return Err((StatusCode::CONFLICT,"The patch request ID is already in use."));
            }
            return Ok((StatusCode::ACCEPTED,Json(json!({"operation_id":input.request_id}))));
        }
        let source: String = row.get(0);
        let now = i64::try_from(crate::clock::epoch_seconds().map_err(internal)?).map_err(internal)?;
        if !supported_upgrade(&source,&input.version) || !(now..=now+30*24*3600).contains(&input.run_at) {
            return Err((StatusCode::BAD_REQUEST,"Choose a newer patch or the next minor version and a future maintenance time."));
        }
        let inserted = tx.execute(
            "INSERT INTO vmotter.vks_control_plane_patches
             (id,cluster_id,actor_id,generation,host_id,host_revision,source_version,target_version,run_at,next_check)
             SELECT $1,$2,$3,$4,$5,$6,$7,$8,to_timestamp($9::bigint::double precision),to_timestamp($9::bigint::double precision)
             WHERE NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_groups g JOIN vmotter.vks_worker_reservations r
                   ON r.group_id=g.id WHERE g.cluster_id=$2 AND r.state NOT IN ('ready','released'))
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.cluster_id=$2 AND t.phase<>'released')
               AND (split_part($7,'.',2)=split_part($8,'.',2) OR vmotter.vks_minor_upgrade_ready($2,$7,$8,$10))
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts w WHERE w.cluster_id=$2
                   AND w.state IN ('waiting','joining','draining','reverting'))
             ON CONFLICT DO NOTHING",
            &[&input.request_id,&cluster,&actor,&row.get::<_,i64>(1),&row.get::<_,Uuid>(2),&row.get::<_,i64>(3),
              &source,&input.version,&input.run_at,&images],
        ).map_err(internal)?;
        if inserted!=1 {
            return Err((StatusCode::CONFLICT,"Complete active operations and make a compatible target worker release available for each group."));
        }
        tx.commit().map_err(internal)?;
        Ok((StatusCode::ACCEPTED,Json(json!({"operation_id":input.request_id}))))
    }).await.map_err(internal)?
}

pub(super) async fn list(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Value>, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    let approved = app
        .config
        .managed_vks_executor
        .as_ref()
        .filter(|settings| settings.accept_requests)
        .map(|settings| settings.control_plane_patches.clone())
        .unwrap_or_default();
    let images = available_worker_images(&app);
    task::spawn_blocking(move || -> Result<_,ApiError> {
        let rows = crate::storage::connect().map_err(internal)?.query(
            "SELECT jsonb_build_object('id',p.id,'state',p.state,'source_version',p.source_version,
                      'target_version',p.target_version,'upgrade_stage',p.upgrade_stage,
                      'worker_plan',CASE WHEN p.upgrade_stage='workers' THEN p.worker_plan END,'run_at',p.run_at,'updated_at',p.updated_at)
             FROM vmotter.vks_control_plane_patches p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE c.id=$1 AND c.project_id=$2 ORDER BY p.updated_at DESC,p.id LIMIT 50",
            &[&cluster,&project,&actor],
        ).map_err(internal)?;
        let mut db = crate::storage::connect().map_err(internal)?;
        let current = db.query_opt(
            "SELECT c.kubernetes_version FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3 AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE c.id=$1 AND c.project_id=$2 AND c.owner_user_id=$3
               AND c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'",
            &[&cluster,&project,&actor],
        ).map_err(internal)?.map(|row| row.get::<_,String>(0));
        let mut versions = Vec::new();
        if let Some(source) = current {
            for version in approved.into_iter().filter(|version| supported_upgrade(&source,version)) {
                let compatible: bool = db.query_one(
                    "SELECT split_part($2,'.',2)=split_part($3,'.',2) OR vmotter.vks_minor_upgrade_ready($1,$2,$3,$4)",
                    &[&cluster,&source,&version,&images],
                ).map_err(internal)?.get(0);
                if compatible {
                    versions.push(version);
                }
            }
        }
        Ok(Json(json!({"operations":rows.into_iter().map(|row| row.get::<_,Value>(0)).collect::<Vec<_>>(),"versions":versions})))
    }).await.map_err(internal)?
}

pub(super) async fn cancel(
    Path((cluster, operation)): Path<(Uuid, Uuid)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<StatusCode, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    task::spawn_blocking(move || -> Result<_,ApiError> {
        let cancelled = crate::storage::connect().map_err(internal)?.execute(
            "UPDATE vmotter.vks_control_plane_patches p SET state='cancelled',updated_at=now()
             FROM vmotter.vks_clusters c JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE p.id=$1 AND p.cluster_id=$2 AND p.cluster_id=c.id AND c.project_id=$3
                AND c.owner_user_id=$4 AND m.user_id=$4 AND (p.state IN ('queued','backing_up','cancelled') OR
                     (p.state='prepared' AND (p.upgrade_stage='drain'
                         OR split_part(p.source_version,'.',2)=split_part(p.target_version,'.',2))))",
            &[&operation,&cluster,&project,&actor],
        ).map_err(internal)?;
        if cancelled!=1 {
            return Err((StatusCode::CONFLICT,"The patch can no longer be cancelled."));
        }
        Ok(StatusCode::NO_CONTENT)
    }).await.map_err(internal)?
}

pub(super) async fn reconcile(app: App, settings: crate::vks::managed_execution::Settings) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(5));
    loop {
        interval.tick().await;
        if let Err(error) = tick(&settings, available_worker_images(&app)).await {
            eprintln!("VMOtter VKS control plane patch: {error:#}");
        }
    }
}

async fn tick(settings: &crate::vks::managed_execution::Settings, images: Value) -> Result<()> {
    let approved: Vec<_> = settings.control_plane_patches.iter().cloned().collect();
    let work = task::spawn_blocking(move || -> Result<Option<Value>> {
        claim(&mut crate::storage::connect()?, &approved, &images)
    })
    .await??;
    let Some(work) = work else { return Ok(()) };
    let deadline = if work["mode"] == "apply" && work["control_plane_patch"]["stage"] == "upgrade" {
        Duration::from_secs(1440)
    } else {
        Duration::from_secs(300)
    };
    let receipt =
        crate::vks::managed_execution::exchange_with_timeout(settings, &work, deadline).await?;
    task::spawn_blocking(move || finish(&mut crate::storage::connect()?, &work, &receipt)).await?
}

fn claim(db: &mut postgres::Client, approved: &[String], images: &Value) -> Result<Option<Value>> {
    Ok(db.query_opt(
            "WITH ready AS (
                SELECT p.id,CASE WHEN p.state='queued' AND split_part(p.source_version,'.',2)<>split_part(p.target_version,'.',2)
                    THEN vmotter.vks_minor_worker_plan(c.id,p.target_version,$2) ELSE p.worker_plan END AS worker_plan,
                    jsonb_strip_nulls(jsonb_build_object(
                  'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,'generation',c.generation,
                  'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,'management_address',host(h.management_address),
                  'host_key_fingerprint',h.host_key_fingerprint,'kubernetes_version',p.source_version,
                  'host_revision',h.revision,'phase','verify','attempt',op.attempts,'api_hostname',c.api_hostname,
                  'mode',CASE WHEN p.state='inspecting' THEN 'inspect' ELSE 'apply' END,
                  'control_plane_patch',jsonb_build_object('id',p.id,'version',p.target_version,'ca',c.control_plane_ca_fingerprint,
                       'stage',CASE WHEN p.state IN ('queued','backing_up') THEN 'backup' ELSE p.upgrade_stage END)
                )) AS work
                FROM vmotter.vks_control_plane_patches p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id AND c.generation=p.generation
                JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id AND r.host_id=p.host_id
                JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.revision=p.host_revision AND h.state='eligible'
                JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation AND op.kind='create' AND op.state='succeeded'
                WHERE p.state IN ('queued','backing_up','prepared','inspecting') AND p.upgrade_stage<>'workers'
                  AND p.next_check<=now() AND c.desired_state='present' AND c.kubernetes_version=p.source_version
                  AND (p.state IN ('queued','inspecting') OR p.upgrade_stage='restore'
                       OR split_part(p.source_version,'.',2)=split_part(p.target_version,'.',2)
                       OR (vmotter.vks_minor_upgrade_ready(c.id,p.source_version,p.target_version,$2)
                           AND p.worker_plan=vmotter.vks_minor_worker_plan(c.id,p.target_version,$2)))
                  AND (p.state<>'queued' OR (
                    NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_groups g JOIN vmotter.vks_worker_reservations w
                        ON w.group_id=g.id WHERE g.cluster_id=c.id AND w.state NOT IN ('ready','released'))
                    AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.cluster_id=c.id AND t.phase<>'released')
                    AND (split_part(p.source_version,'.',2)=split_part(p.target_version,'.',2)
                       OR vmotter.vks_minor_upgrade_ready(c.id,p.source_version,p.target_version,$2))
                    AND NOT EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts w WHERE w.cluster_id=c.id
                        AND w.state IN ('waiting','joining','draining','reverting'))
                  ))
                  AND (p.state='inspecting' OR p.upgrade_stage='restore' OR (
                      p.target_version=ANY($1) AND (
                        (p.upgrade_stage='upgrade' AND p.state='prepared'
                          AND split_part(p.source_version,'.',2)<>split_part(p.target_version,'.',2))
                        OR (c.owner_user_id=p.actor_id AND EXISTS (
                          SELECT 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
                          WHERE u.id=p.actor_id AND u.enabled AND m.project_id=c.project_id AND m.role='operator'
                        ))
                      )
                  ))
                ORDER BY p.next_check,p.id LIMIT 1 FOR UPDATE OF p,c SKIP LOCKED
             )
             UPDATE vmotter.vks_control_plane_patches p SET state=CASE WHEN p.state IN ('queued','backing_up') THEN 'backing_up' ELSE 'inspecting' END,
                 next_check=now()+CASE WHEN p.state='prepared' AND p.upgrade_stage='upgrade'
                     THEN interval '25 minutes' ELSE interval '6 minutes' END,
                 updated_at=now(),worker_plan=ready.worker_plan
             FROM ready WHERE p.id=ready.id RETURNING ready.work",
            &[&approved,images],
        )?.map(|row| row.get(0)))
}

fn finish(db: &mut postgres::Client, work: &Value, receipt: &Value) -> Result<()> {
    let patch = &work["control_plane_patch"];
    if receipt["outcome"] == "pending"
        && [
            "operation_id",
            "cluster_id",
            "generation",
            "machine_id",
            "host_key_fingerprint",
            "phase",
        ]
        .iter()
        .all(|key| receipt[*key] == work[*key])
    {
        let operation: Uuid = serde_json::from_value(patch["id"].clone())?;
        db.execute(
            "UPDATE vmotter.vks_control_plane_patches SET next_check=now()+interval '30 seconds'
             WHERE id=$1 AND state='inspecting' AND upgrade_stage=$2",
            &[&operation, &patch["stage"].as_str()],
        )?;
        return Ok(());
    }
    if !matches!(
        receipt["outcome"].as_str(),
        Some("complete" | "unstarted" | "retry_safe")
    ) {
        return Ok(());
    }
    ensure!(["operation_id","cluster_id","generation","machine_id","host_key_fingerprint","phase"]
        .iter().all(|key| receipt[*key]==work[*key]) && receipt["control_plane_patch"]==*patch
        && receipt["ca_fingerprint"]==patch["ca"]
        && receipt["backup"]["revision"].as_u64().is_some_and(|revision| revision>0)
        && receipt["backup"]["sha256"].as_str().is_some_and(|hash| hash.len()==64 && hash.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid control plane patch receipt");
    let operation: Uuid = serde_json::from_value(work["control_plane_patch"]["id"].clone())?;
    let mut tx = db.transaction()?;
    let stage = patch["stage"]
        .as_str()
        .context("missing VKS upgrade stage")?;
    if stage == "backup" {
        ensure!(receipt["outcome"] == "complete");
        tx.execute(
            "UPDATE vmotter.vks_control_plane_patches SET state='prepared',backup=$2,next_check=now(),updated_at=now(),
                 upgrade_stage=CASE WHEN split_part(source_version,'.',2)=split_part(target_version,'.',2)
                               THEN 'upgrade' ELSE 'drain' END
             WHERE id=$1 AND state='backing_up'",
            &[&operation,&receipt["backup"]],
        )?;
        tx.commit()?;
        return Ok(());
    }

    if matches!(
        receipt["outcome"].as_str(),
        Some("unstarted" | "retry_safe")
    ) {
        ensure!(work["mode"] == "inspect" && matches!(stage, "drain" | "upgrade" | "restore"));
        tx.execute(
            "UPDATE vmotter.vks_control_plane_patches SET state='prepared',next_check=now()+interval '30 seconds',updated_at=now()
             WHERE id=$1 AND state='inspecting' AND backup=$2 AND upgrade_stage=$3",
            &[&operation,&receipt["backup"],&stage],
        )?;
        tx.commit()?;
        return Ok(());
    }
    let next = match stage {
        "drain" => Some("upgrade"),
        "upgrade"
            if work["kubernetes_version"]
                .as_str()
                .and_then(|v| v.split('.').nth(1))
                != patch["version"].as_str().and_then(|v| v.split('.').nth(1)) =>
        {
            Some("restore")
        }
        "upgrade" | "restore" => None,
        _ => anyhow::bail!("unknown control plane upgrade stage"),
    };
    if let Some(next) = next {
        tx.execute(
            "UPDATE vmotter.vks_control_plane_patches SET state='prepared',upgrade_stage=$4,next_check=now(),updated_at=now()
             WHERE id=$1 AND state='inspecting' AND backup=$2 AND upgrade_stage=$3",
            &[&operation,&receipt["backup"],&stage,&next],
        )?;
        tx.commit()?;
        return Ok(());
    }

    let row = tx.query_one(
            "SELECT p.cluster_id,p.host_id,p.target_version
             FROM vmotter.vks_control_plane_patches p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id
               AND c.generation=p.generation AND c.kubernetes_version=p.source_version AND c.desired_state='present'
             JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id AND r.host_id=p.host_id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=p.host_id AND h.revision=p.host_revision AND h.state='eligible'
             WHERE p.id=$1 AND p.state='inspecting' AND c.control_plane_ca_fingerprint=$2 AND p.backup=$3 AND p.upgrade_stage=$4 FOR UPDATE OF p,c,h",
            &[&operation,&work["control_plane_patch"]["ca"].as_str(),&receipt["backup"],&stage],
        )?;
    let cluster: Uuid = row.get(0);
    let host: Uuid = row.get(1);
    let version: String = row.get(2);
    tx.execute(
        "UPDATE vmotter.vks_clusters SET kubernetes_version=$2 WHERE id=$1",
        &[&cluster, &version],
    )?;
    tx.execute(
        "UPDATE vmotter.vks_control_plane_hosts SET kubernetes_version=$2 WHERE id=$1",
        &[&host, &version],
    )?;
    tx.execute(
        "UPDATE vmotter.vks_control_plane_patches
         SET state=CASE WHEN jsonb_array_length(worker_plan)>0 THEN 'prepared' ELSE 'succeeded' END,
             upgrade_stage=CASE WHEN jsonb_array_length(worker_plan)>0 THEN 'workers' ELSE upgrade_stage END,
             backup=$2,updated_at=now() WHERE id=$1",
        &[&operation,&receipt["backup"]],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn patch_requires_backup_then_inspects_interrupted_execution() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('patch','patch');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('patch','fixture');
             INSERT INTO vmotter.project_members(project_id,user_id,role)
               SELECT 'patch',id,'operator' FROM vmotter.users WHERE username='patch';
             INSERT INTO vmotter.network_regions(name) VALUES ('patch');
             INSERT INTO vmotter.network_zones(region_id,name)
               SELECT id,'patch' FROM vmotter.network_regions WHERE name='patch';
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
               SELECT 'patch',id,'patch' FROM vmotter.network_regions WHERE name='patch';
             INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,
                  desired_state,observed_state,control_plane_ca_fingerprint)
               SELECT 'managed','patch',v.project_id,u.id,v.region_id,v.id,'1.38.0','present','ready','SHA256:'||repeat('b',43)
               FROM vmotter.vpcs v CROSS JOIN vmotter.users u WHERE v.project_id='patch' AND u.username='patch';
             INSERT INTO vmotter.vks_control_plane_hosts(machine_id,management_address,host_key_fingerprint,
                  region_id,zone_id,kubernetes_version,state,registered_by,verified_by,verified_at,verification_reference)
               SELECT gen_random_uuid(),'10.31.0.20','SHA256:'||repeat('a',43),z.region_id,z.id,'1.38.0','eligible',
                      u.id,u.id,now(),'lab' FROM vmotter.network_zones z CROSS JOIN vmotter.users u
               WHERE z.name='patch' AND u.username='patch';
             INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
               SELECT c.id,h.id FROM vmotter.vks_clusters c JOIN vmotter.vks_control_plane_hosts h USING(region_id)
               WHERE c.project_id='patch';
             INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,request_hash,generation,
                  kind,state,phase,attempts,execution_host_revision)
              SELECT id,project_id,owner_user_id,'create',decode(repeat('aa',32),'hex'),generation,'create','succeeded','complete',1,1
              FROM vmotter.vks_clusters WHERE project_id='patch';
             INSERT INTO vmotter.vks_control_plane_patches(id,cluster_id,actor_id,generation,host_id,host_revision,
                  source_version,target_version,run_at,next_check)
              SELECT gen_random_uuid(),c.id,c.owner_user_id,c.generation,r.host_id,1,'1.38.0','1.38.1',now(),now()
              FROM vmotter.vks_clusters c JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
              WHERE c.project_id='patch';",
        )?;
        let approved = ["1.38.1".to_owned()];
        assert!(claim(&mut db, &[], &json!({}))?.is_none());
        let work = claim(&mut db, &approved, &json!({}))?.expect("backup");
        assert_eq!(work["control_plane_patch"]["stage"], "backup");
        assert!(
            db.execute(
                "UPDATE vmotter.vks_clusters SET desired_state='absent' WHERE project_id='patch'",
                &[]
            )
            .is_err()
        );
        assert!(claim(&mut db, &approved, &json!({}))?.is_none());
        let receipt = |work: &Value, result: &str| -> Value {
            let mut reply = work.clone();
            reply["outcome"] = json!(result);
            reply["backup"] = json!({"revision":1,"bytes":32,"sha256":"a".repeat(64)});
            reply["ca_fingerprint"] = work["control_plane_patch"]["ca"].clone();
            reply
        };
        finish(&mut db, &work, &receipt(&work, "complete"))?;
        let apply = claim(&mut db, &approved, &json!({}))?.expect("upgrade");
        assert_eq!(apply["control_plane_patch"]["stage"], "upgrade");
        assert_eq!(apply["mode"], "apply");
        db.execute(
            "UPDATE vmotter.vks_control_plane_patches SET next_check=now()",
            &[],
        )?;
        let inspect = claim(&mut db, &approved, &json!({}))?.expect("inspection");
        assert_eq!(inspect["mode"], "inspect");
        let mut proof = receipt(&inspect, "complete");
        proof["backup"]["sha256"] = json!("b".repeat(64));
        assert!(finish(&mut db, &inspect, &proof).is_err());
        finish(&mut db, &inspect, &receipt(&inspect, "complete"))?;
        assert!(claim(&mut db, &approved, &json!({}))?.is_none());
        let final_state = db.query_one(
            "SELECT c.kubernetes_version,h.kubernetes_version,p.state
             FROM vmotter.vks_control_plane_patches p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=p.host_id",&[],
        )?;
        assert_eq!(final_state.get::<_, String>(0), "1.38.1");
        assert_eq!(final_state.get::<_, String>(1), "1.38.1");
        assert_eq!(final_state.get::<_, String>(2), "succeeded");
        db.batch_execute(
            "INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
               SELECT v.id,z.id,z.region_id,'workers','172.31.0.0/28',4500
               FROM vmotter.vpcs v JOIN vmotter.network_zones z USING(region_id) WHERE v.project_id='patch';
             INSERT INTO vmotter.vks_worker_releases(id,image,image_sha256,kubernetes_version)
               VALUES ('minor-source','minor-fixture',repeat('a',64),'1.38.1'),
                      ('minor-target','minor-fixture',repeat('b',64),'1.39.0');
             INSERT INTO vmotter.instance_templates(id,name,image,vcpus,memory_mib)
               VALUES (gen_random_uuid(),'minor','minor-fixture',2,2048);
             INSERT INTO vmotter.project_compute_quotas(project_id,vm_limit) VALUES ('patch',2);",
        )?;
        let row = db.query_one(
            "SELECT c.id,c.owner_user_id,s.id,t.id FROM vmotter.vks_clusters c
             JOIN vmotter.subnets s ON s.vpc_id=c.vpc_id CROSS JOIN vmotter.instance_templates t
             WHERE c.project_id='patch' AND t.name='minor'",
            &[],
        )?;
        let (cluster, actor, subnet, template): (Uuid, Uuid, Uuid, Uuid) =
            (row.get(0), row.get(1), row.get(2), row.get(3));
        let group: Uuid = db.query_one(
            "SELECT group_id FROM vmotter.reserve_vks_worker_group($1,'patch',$2,'workers',$3,'minor-source',$4,1,1,NULL)",
            &[&actor,&cluster,&subnet,&template],
        )?.get(0);
        db.execute(
            "UPDATE vmotter.vks_worker_reservations SET state='ready',node_uid=gen_random_uuid() WHERE group_id=$1",
            &[&group],
        )?;
        let minor = Uuid::new_v4();
        db.execute(
            "INSERT INTO vmotter.vks_control_plane_patches(id,cluster_id,actor_id,generation,host_id,host_revision,
                  source_version,target_version,run_at,next_check)
              SELECT $1,c.id,c.owner_user_id,c.generation,r.host_id,1,'1.38.1','1.39.0',now(),now()
              FROM vmotter.vks_clusters c JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
              WHERE c.id=$2", &[&minor,&cluster],
        )?;
        let approved = ["1.39.0".to_owned()];
        assert!(claim(&mut db, &approved, &json!({}))?.is_none());
        let images = json!({subnet.to_string():["minor-fixture"]});
        let mut drain = None;
        for stage in ["backup", "drain", "upgrade", "restore"] {
            if stage == "drain" {
                assert!(claim(&mut db, &approved, &json!({}))?.is_none());
            }
            let work = claim(&mut db, &approved, &images)?.expect("minor upgrade stage");
            assert_eq!(work["control_plane_patch"]["stage"], stage);
            if stage == "drain" {
                drain = Some(work.clone());
            }
            if stage == "restore" {
                let stale = drain.as_ref().unwrap();
                finish(&mut db, stale, &receipt(stale, "complete"))?;
                let current: String = db
                    .query_one(
                        "SELECT upgrade_stage FROM vmotter.vks_control_plane_patches WHERE id=$1",
                        &[&minor],
                    )?
                    .get(0);
                assert_eq!(current, "restore");
            }
            finish(&mut db, &work, &receipt(&work, "complete"))?;
        }
        assert!(claim(&mut db, &approved, &images)?.is_none());
        db.query_one("SELECT vmotter.advance_vks_minor_worker_plan()", &[])?;
        db.query_one("SELECT vmotter.advance_vks_minor_worker_plan()", &[])?;
        let rollout = db.query_one(
            "SELECT w.release_id,p.state,p.upgrade_stage
             FROM vmotter.vks_managed_worker_rollouts w JOIN vmotter.vks_control_plane_patches p ON p.id=w.control_plane_upgrade_id
             WHERE w.control_plane_upgrade_id=$1",&[&minor],
        )?;
        assert_eq!(rollout.get::<_, String>(0), "minor-target");
        assert_eq!(rollout.get::<_, String>(1), "prepared");
        assert_eq!(rollout.get::<_, String>(2), "workers");
        assert!(
            !db.query_one("SELECT vmotter.vks_workers_on_minor($1,'39')", &[&cluster])?
                .get::<_, bool>(0)
        );

        Ok(())
    }

    #[test]
    fn allows_patches_and_exactly_one_minor_step() {
        assert!(super::supported_upgrade("1.38.0", "1.38.2"));
        assert!(super::supported_upgrade("1.38.9", "1.39.0"));
        for invalid in [
            "1.40.0",
            "1.37.9",
            "1.38.0",
            "1.38.01",
            "v1.38.2",
            "1.38.2-rc",
        ] {
            assert!(!super::supported_upgrade("1.38.0", invalid));
        }
    }
}
