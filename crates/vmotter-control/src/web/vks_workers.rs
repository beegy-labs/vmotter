use super::*;
use axum::Extension;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GroupRequest {
    subnet_id: Uuid,
    release_id: String,
    template_id: Uuid,
    template_revision: i32,
    desired: i32,
    revision: Option<i64>,
}

pub(super) const WORKER_OPTIONS_SQL: &str = "SELECT jsonb_build_object('enabled',true,'subnets',(
                SELECT coalesce(jsonb_agg(jsonb_build_object('id',s.id,'name',s.name,'zone',z.name)
                    ORDER BY z.name,s.name,s.id),'[]'::jsonb)
                FROM vmotter.subnets s JOIN vmotter.network_zones z ON z.id=s.zone_id
                WHERE s.id=ANY($4) AND s.vpc_id=c.vpc_id AND s.region_id=c.region_id AND NOT s.external_dhcp
             ),'profiles',(
                SELECT coalesce(jsonb_agg(jsonb_build_object('release_id',r.id,'template_id',t.id,
                    'revision',t.revision,'name',t.name,'subnet_ids',locations.ids) ORDER BY t.name,r.id,t.id),'[]'::jsonb)
                FROM vmotter.vks_worker_releases r JOIN vmotter.instance_templates t ON t.image=r.image AND t.enabled
                CROSS JOIN LATERAL (
                    SELECT coalesce(jsonb_agg(s.id ORDER BY s.id),'[]'::jsonb) AS ids
                    FROM vmotter.subnets s
                    WHERE s.id=ANY($4) AND s.vpc_id=c.vpc_id AND s.region_id=c.region_id
                        AND NOT s.external_dhcp AND ($5::jsonb->s.id::text) ? r.image
                ) locations
                WHERE r.enabled AND r.kubernetes_version=c.kubernetes_version AND jsonb_array_length(locations.ids)>0
             ))
             FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3 AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed' AND c.desired_state='present'";

pub(super) async fn group_options(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Value>, ApiError> {
    let Some((Extension(auth::Principal(actor)), settings)) = principal.zip(
        app.config.managed_vks_executor.as_ref().filter(|s| s.accept_requests),
    ) else {
        return Ok(Json(json!({"enabled":false})));
    };
    let mut images = serde_json::Map::new();
    let subnets: Vec<_> = settings.worker_subnets.iter().copied().filter(|id| {
        let Some(worker) = app.config.managed_subnets.get(id)
            .and_then(|profile| app.config.workers.get(&profile.worker))
            .filter(|worker| worker.management_network.is_some())
        else { return false };
        images.insert(id.to_string(),json!(worker.images.keys().collect::<Vec<_>>()));
        true
    }).collect();
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let row = crate::storage::connect().map_err(internal)?.query_opt(
            WORKER_OPTIONS_SQL,
            &[&cluster,&project,&actor,&subnets,&Value::Object(images)],
        ).map_err(internal)?;
        Ok(Json(row.map_or_else(|| json!({"enabled":false}), |row| row.get(0))))
    }).await.map_err(internal)?
}

pub(super) async fn reserve_group(
    State(app): State<App>,
    Path((cluster, name)): Path<(Uuid, String)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(request): Json<GroupRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    fn error(status: StatusCode, code: &str) -> (StatusCode, Json<Value>) {
        (status, Json(json!({"code":code})))
    }

    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err(error(
            StatusCode::FORBIDDEN,
            "managed_vks_operator_required",
        ));
    };
    let settings = app
        .config
        .managed_vks_executor
        .as_ref()
        .filter(|s| s.accept_requests)
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "managed_vks_unavailable"))?;
    let worker = app.config.managed_subnets.get(&request.subnet_id)
        .filter(|_| settings.worker_subnets.contains(&request.subnet_id))
        .and_then(|profile| app.config.workers.get(&profile.worker))
        .filter(|worker| worker.management_network.is_some())
        .ok_or_else(|| error(StatusCode::BAD_REQUEST,"invalid_vks_worker_subnet"))?;
    let images: Vec<_> = worker.images.keys().cloned().collect();
    task::spawn_blocking(move || {
        let mut db = crate::storage::connect()
            .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"))?;
        let image_available: bool = db.query_one(
            "SELECT EXISTS (SELECT 1 FROM vmotter.vks_worker_releases WHERE id=$1 AND image=ANY($2) AND enabled)",
            &[&request.release_id,&images],
        ).map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"))?.get(0);
        if !image_available {
            return Err(error(StatusCode::BAD_REQUEST,"invalid_vks_worker_group"));
        }
        let row = db.query_one(
            "SELECT group_id,revision FROM vmotter.reserve_vks_worker_group($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            &[&actor,&project,&cluster,&name,&request.subnet_id,&request.release_id,&request.template_id,
              &request.template_revision,&request.desired,&request.revision],
        ).map_err(|failure| match failure.code().map(postgres::error::SqlState::code) {
            Some("42501") => error(StatusCode::FORBIDDEN,"managed_vks_operator_required"),
            Some("22023") => error(StatusCode::BAD_REQUEST,"invalid_vks_worker_group"),
            Some("P7401") => error(StatusCode::CONFLICT,"quota_exceeded"),
            Some("P7402") => error(StatusCode::CONFLICT,"vks_worker_group_conflict"),
            Some("P7403") => error(StatusCode::CONFLICT,"capacity_unavailable"),
            _ => error(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"),
        })?;
        let id: Uuid = row.get(0);
        let revision: i64 = row.get(1);
        Ok((StatusCode::ACCEPTED,Json(json!({"group_id":id,"revision":revision}))))
    }).await.map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"))?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RolloutRequest {
    request_id: Uuid,
    group_id: Uuid,
    revision: i64,
    release_id: String,
    template_id: Uuid,
    template_revision: i32,
}

pub(super) async fn start_rollout(
    State(app): State<App>,
    Path((cluster,name)): Path<(Uuid,String)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<RolloutRequest>,
) -> Result<(StatusCode,Json<Value>),ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN,"A managed VKS account is required."));
    };
    let settings = app.config.managed_vks_executor.as_ref().filter(|s| s.accept_requests)
        .ok_or((StatusCode::SERVICE_UNAVAILABLE,"Managed VKS worker changes are unavailable."))?;
    let images: BTreeMap<Uuid,Vec<String>> = settings.worker_subnets.iter().filter_map(|subnet| {
        let profile = app.config.managed_subnets.get(subnet)?;
        let worker = app.config.workers.get(&profile.worker)?;
        worker.management_network.as_ref()?;
        Some((*subnet,worker.images.keys().cloned().collect()))
    }).collect();
    task::spawn_blocking(move || -> Result<_,ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        tx.query_one("SELECT 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE",&[])
            .map_err(internal)?;
        let group = tx.query_opt(
            "SELECT c.generation,g.subnet_id,g.revision,g.release_id
             FROM vmotter.vks_clusters c JOIN vmotter.vks_worker_groups g ON g.cluster_id=c.id AND g.project_id=c.project_id
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$5 AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'
               AND g.id=$3 AND g.name=$4 AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL
             FOR UPDATE OF c,g",
            &[&cluster,&project,&input.group_id,&name,&actor],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND,"Managed VKS worker group not found."))?;
        if let Some(previous) = tx.query_opt(
            "SELECT group_id=$2 AND actor_id=$3 AND group_revision=$4 AND release_id=$5 AND template_id=$6 AND template_revision=$7
             FROM vmotter.vks_managed_worker_rollouts WHERE id=$1",
            &[&input.request_id,&input.group_id,&actor,&input.revision,&input.release_id,&input.template_id,&input.template_revision],
        ).map_err(internal)? {
            if previous.get::<_,bool>(0) { return Ok((StatusCode::ACCEPTED,Json(json!({"operation_id":input.request_id})))); }
            return Err((StatusCode::CONFLICT,"The rollout request ID is already in use."));
        }
        if group.get::<_,i64>(2)!=input.revision || group.get::<_,String>(3)==input.release_id {
            return Err((StatusCode::CONFLICT,"Choose a different release for the current worker group."));
        }
        let available = images.get(&group.get::<_,Uuid>(1)).cloned().unwrap_or_default();
        let inserted = tx.execute(
            "INSERT INTO vmotter.vks_managed_worker_rollouts
                 (id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision,control_plane_upgrade_id)
             SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,
                (SELECT p.id FROM vmotter.vks_control_plane_patches p WHERE p.cluster_id=$2 AND p.state='prepared'
                      AND p.upgrade_stage='workers')
             FROM vmotter.vks_worker_groups g JOIN vmotter.vks_clusters c ON c.id=g.cluster_id
             JOIN vmotter.vks_worker_releases l ON l.id=$7 AND l.enabled AND l.kubernetes_version=c.kubernetes_version
             JOIN vmotter.instance_templates t ON t.id=$8 AND t.revision=$9 AND t.image=l.image AND t.enabled
             WHERE g.id=$3 AND l.image=ANY($10)
               AND (g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib)=(t.vcpus,t.memory_mib,t.root_disk_gib,t.data_disk_gib)
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_patches p WHERE p.cluster_id=c.id
                  AND p.state IN ('queued','backing_up','prepared','inspecting')
                  AND NOT (p.upgrade_stage='workers' AND EXISTS (
                      SELECT 1 FROM jsonb_to_recordset(p.worker_plan) AS plan(group_id uuid,release_id text,template_id uuid,template_revision integer)
                      WHERE (plan.group_id,plan.release_id,plan.template_id,plan.template_revision)=(g.id,l.id,t.id,t.revision)
                  )))
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements r WHERE r.cluster_id=c.id AND r.phase<>'released')
             ON CONFLICT DO NOTHING",
            &[&input.request_id,&cluster,&input.group_id,&actor,&group.get::<_,i64>(0),&input.revision,
                &input.release_id,&input.template_id,&input.template_revision,&available],
        ).map_err(internal)?;
        if inserted!=1 {
            return Err((StatusCode::CONFLICT,"Choose an available release with the same worker size and no active maintenance."));
        }
        tx.commit().map_err(internal)?;
        Ok((StatusCode::ACCEPTED,Json(json!({"operation_id":input.request_id}))))
    }).await.map_err(internal)?
}

pub(super) async fn cancel_rollout(
    Path((cluster,name,operation)): Path<(Uuid,String,Uuid)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<StatusCode,ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN,"A managed VKS account is required."));
    };
    task::spawn_blocking(move || -> Result<_,ApiError> {
        let changed = crate::storage::connect().map_err(internal)?.execute(
            "UPDATE vmotter.vks_managed_worker_rollouts w SET state='cancelled',updated_at=now()
             FROM vmotter.vks_worker_groups g JOIN vmotter.project_members m ON m.project_id=g.project_id AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE w.id=$1 AND w.cluster_id=$2 AND w.group_id=g.id AND g.name=$3 AND g.project_id=$4 AND m.user_id=$5
               AND w.state IN ('waiting','cancelled') AND w.replacement IS NULL",
            &[&operation,&cluster,&name,&project,&actor],
        ).map_err(internal)?;
        if changed!=1 { return Err((StatusCode::CONFLICT,"The worker rollout has an active replacement.")); }
        Ok(StatusCode::NO_CONTENT)
    }).await.map_err(internal)?
}

pub(super) async fn place_next(app: &App) -> Result<()> {
    let Some(settings) = &app.config.managed_vks_executor else {
        return Ok(());
    };
    let subnets = settings.worker_subnets.iter().copied().collect::<Vec<_>>();
    let (candidates,overrides) = task::spawn_blocking(move || -> Result<_> {
        let mut db = crate::storage::connect()?;
        db.query_one("SELECT vmotter.advance_vks_minor_worker_plan()", &[])?;
        db.query_one("SELECT vmotter.advance_managed_worker_rollout($1)", &[&subnets])?;
        let rows = db.query(
            "SELECT DISTINCT ON (g.subnet_id) r.id,g.subnet_id,l.image,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib
             FROM vmotter.vks_worker_reservations r
             JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
             JOIN vmotter.vks_worker_releases l ON l.id=coalesce(r.rollout_release_id,g.release_id) AND l.enabled
             JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
             WHERE r.state='awaiting_host' AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id) AND g.subnet_id=ANY($1)
               AND c.desired_state='present' AND c.observed_state='ready'
             ORDER BY g.subnet_id,r.created_at,r.id", &[&subnets],
        )?;
        let candidates = rows.into_iter().map(|row| {
            (row.get::<_,Uuid>(0),row.get::<_,Uuid>(1),row.get::<_,String>(2),jobs::vm_size(&row))
        }).collect::<Vec<_>>();
        Ok((candidates,crate::compute::allocation::worker_cpu_allocations()?))
    }).await??;
    for (reservation, subnet, image, size) in candidates {
        let Some(profile) = app.config.managed_subnets.get(&subnet) else {
            continue;
        };
        let Some(worker) = app.config.workers.get(&profile.worker) else {
            continue;
        };
        if !worker.images.contains_key(&image) || worker.management_network.is_none() {
            continue;
        }
        let percent = overrides
            .get(&profile.worker)
            .copied()
            .unwrap_or(worker.cpu_allocation_percent);
        let live =
            capacity::probe_worker_capacity(&app.config, profile.worker.clone(), percent).await;
        if !live.capacity.is_some_and(|capacity| capacity.fits(size))
            || execution::check_worker_storage(&app.config, worker, size)
                .await
                .is_err()
        {
            continue;
        }

        // VM tasks on this controller share the same slot. The DB function also
        // serializes worker reservations and rejects a pending VM on that host.
        let Ok(_permit) = app.slots.clone().try_acquire_owned() else {
            return Ok(());
        };
        let worker_name = profile.worker.clone();
        let placed = task::spawn_blocking(move || -> Result<bool> {
            let mut db = crate::storage::connect()?;
            let (private, public) = crate::dns::new_labels();
            let row = db.query_one(
                "SELECT vmotter.materialize_vks_worker($1,$2,$3,$4)",
                &[&reservation, &worker_name, &private, &public],
            )?;
            Ok(row.get::<_, Option<Uuid>>(0).is_some())
        })
        .await??;
        if placed {
            return Ok(());
        }
    }
    Ok(())
}


#[cfg(test)]
mod rollout_tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn worker_rollout_keeps_original_until_fresh_replacement_and_port_release() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('rollout','rollout');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('rollout','fixture');
             INSERT INTO vmotter.project_members(project_id,user_id,role)
                 SELECT 'rollout',id,'operator' FROM vmotter.users WHERE username='rollout';
             INSERT INTO vmotter.network_regions(name) VALUES ('rollout');
             INSERT INTO vmotter.network_zones(region_id,name)
                 SELECT id,'a' FROM vmotter.network_regions WHERE name='rollout';
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
                 SELECT 'rollout',id,'rollout' FROM vmotter.network_regions WHERE name='rollout';
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
                 SELECT v.id,z.id,z.region_id,'workers','172.31.0.0/28',4500
                 FROM vmotter.vpcs v JOIN vmotter.network_zones z USING(region_id) WHERE v.project_id='rollout';
             INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state,observed_state)
                 SELECT 'managed','rollout',v.project_id,u.id,v.region_id,v.id,'1.38.0','present','ready'
                 FROM vmotter.vpcs v CROSS JOIN vmotter.users u WHERE v.project_id='rollout' AND u.username='rollout';
             INSERT INTO vmotter.vks_worker_releases(id,image,image_sha256,kubernetes_version)
                 VALUES ('source','fixture',repeat('a',64),'1.38.0'),('target','fixture',repeat('b',64),'1.38.0');
             INSERT INTO vmotter.instance_templates(id,name,image,vcpus,memory_mib)
                 VALUES (gen_random_uuid(),'rollout','fixture',2,2048);
             INSERT INTO vmotter.project_compute_quotas(project_id,vm_limit) VALUES ('rollout',1);"
        )?;
        let row = db.query_one(
            "SELECT c.id,c.owner_user_id,s.id,t.id FROM vmotter.vks_clusters c
             JOIN vmotter.subnets s ON s.vpc_id=c.vpc_id
             CROSS JOIN vmotter.instance_templates t WHERE c.project_id='rollout' AND t.name='rollout'", &[],
        )?;
        let (cluster,actor,subnet,template): (Uuid,Uuid,Uuid,Uuid) = (row.get(0),row.get(1),row.get(2),row.get(3));
        let group: Uuid = db.query_one(
            "SELECT group_id FROM vmotter.reserve_vks_worker_group($1,'rollout',$2,'workers',$3,'source',$4,1,1,NULL)",
            &[&actor,&cluster,&subnet,&template],
        )?.get(0);
        let old_uid = Uuid::new_v4();
        let original: Uuid = db.query_one(
            "UPDATE vmotter.vks_worker_reservations SET state='ready',node_uid=$2 WHERE group_id=$1 RETURNING id",
            &[&group,&old_uid],
        )?.get(0);
        let rollout = Uuid::new_v4();
        db.execute(
            "INSERT INTO vmotter.vks_managed_worker_rollouts(id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision)
             VALUES ($1,$2,$3,$4,1,1,'target',$5,1)", &[&rollout,&cluster,&group,&actor,&template],
        )?;
        let observe = |db: &mut postgres::Client, nodes: Value| -> Result<()> {
            db.execute(
                "INSERT INTO vmotter.vks_node_observations VALUES ($1,1,now(),$2)
                 ON CONFLICT(cluster_id) DO UPDATE SET checked_at=excluded.checked_at,nodes=excluded.nodes",
                &[&cluster,&nodes],
            )?;
            Ok(())
        };
        let tick = |db: &mut postgres::Client| -> Result<()> {
            db.query_one("SELECT vmotter.advance_managed_worker_rollout($1)",&[&vec![subnet]])?;
            Ok(())
        };
        let reason = |db: &mut postgres::Client| -> Result<Option<String>> {
            Ok(db.query_one("SELECT reason FROM vmotter.vks_managed_worker_rollouts WHERE id=$1",&[&rollout])?.get(0))
        };
        let old = json!({"uid":old_uid,"ready":true,"master":false});
        observe(&mut db,json!([old]))?;
        tick(&mut db)?;
        assert_eq!(reason(&mut db)?.as_deref(),Some("surge_budget_unavailable"));
        assert!(db.execute("UPDATE vmotter.vks_worker_groups SET desired_count=2 WHERE id=$1",&[&group]).is_err());
        db.execute("UPDATE vmotter.project_compute_quotas SET vm_limit=2 WHERE project_id='rollout'",&[])?;
        tick(&mut db)?;
        let replacement: Uuid = db.query_one(
            "SELECT replacement FROM vmotter.vks_managed_worker_rollouts WHERE id=$1 AND state='joining' AND victim=$2",
            &[&rollout,&original],
        )?.get(0);
        let new_uid = Uuid::new_v4();
        db.execute("UPDATE vmotter.vks_worker_reservations SET state='ready',node_uid=$2 WHERE id=$1",&[&replacement,&new_uid])?;
        tick(&mut db)?;
        assert_eq!(reason(&mut db)?.as_deref(),Some("replacement_not_confirmed"));
        assert!(db.query_opt("SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=$1",&[&original])?.is_none());
        observe(&mut db,json!([old,{"uid":new_uid,"ready":true,"master":false}]))?;
        tick(&mut db)?;
        assert!(db.query_opt("SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=$1 AND phase='awaiting_drain'",&[&original])?.is_some());
        tick(&mut db)?;
        let before: String = db.query_one("SELECT release_id FROM vmotter.vks_worker_groups WHERE id=$1",&[&group])?.get(0);
        assert_eq!(before,"source");
        db.execute("UPDATE vmotter.vks_worker_reservations SET state='released' WHERE id=$1",&[&original])?;
        db.execute("UPDATE vmotter.vks_worker_retirements SET phase='released' WHERE reservation_id=$1",&[&original])?;
        tick(&mut db)?;
        tick(&mut db)?;
        let after = db.query_one(
            "SELECT g.release_id,g.desired_count,w.state FROM vmotter.vks_worker_groups g
             JOIN vmotter.vks_managed_worker_rollouts w ON w.group_id=g.id WHERE g.id=$1",&[&group],
        )?;
        assert_eq!(after.get::<_,String>(0),"target");
        assert_eq!(after.get::<_,i32>(1),1);
        assert_eq!(after.get::<_,String>(2),"succeeded");
        let failing = Uuid::new_v4();
        db.execute(
            "INSERT INTO vmotter.vks_managed_worker_rollouts(id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision)
             VALUES ($1,$2,$3,$4,1,2,'source',$5,1)", &[&failing,&cluster,&group,&actor,&template],
        )?;
        tick(&mut db)?;
        let failed_worker: Uuid = db.query_one(
            "SELECT replacement FROM vmotter.vks_managed_worker_rollouts WHERE id=$1 AND state='joining'",
            &[&failing],
        )?.get(0);
        db.execute("UPDATE vmotter.vks_worker_reservations SET state='failed' WHERE id=$1",&[&failed_worker])?;
        tick(&mut db)?;
        assert!(db.query_opt("SELECT 1 FROM vmotter.vks_managed_worker_rollouts WHERE id=$1 AND state='reverting'",&[&failing])?.is_some());
        assert!(db.query_opt("SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=$1 AND phase='inspect_vm'",&[&failed_worker])?.is_some());
        assert!(db.query_opt("SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=$1",&[&replacement])?.is_none());
        Ok(())
    }
}
