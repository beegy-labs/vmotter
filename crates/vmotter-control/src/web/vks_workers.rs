use super::vks_retirement::{Failure, failure, verified_actor};
use super::*;
use axum::Extension;
use serde_json::json;

pub(super) fn available_worker_images(app: &App) -> BTreeMap<Uuid, Vec<String>> {
    app.config
        .managed_vks_executor
        .iter()
        .flat_map(|settings| &settings.worker_subnets)
        .filter_map(|subnet| {
            let profile = app.config.managed_subnets.get(subnet)?;
            let images = profile.placements()
                .filter_map(|p| app.config.workers.get(&p.worker))
                .filter(|w| w.management_network.is_some())
                .flat_map(|w| w.images.keys().cloned())
                .collect::<std::collections::BTreeSet<_>>();
            (!images.is_empty()).then(|| (*subnet, images.into_iter().collect()))
        })
        .collect()
}

pub(super) async fn list_nodes(
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Value>, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    task::spawn_blocking(move || {
        let row = crate::storage::connect()
            .map_err(internal)?
            .query_opt(
                include_str!(concat!(env!("OUT_DIR"), "/vks_nodes.sql")),
                &[&cluster, &project, &actor],
            )
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "Managed VKS cluster not found."))?;
        Ok(Json(row.get(0)))
    })
    .await
    .map_err(internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddNodes {
    request_id: Uuid,
    count: i32,
    subnet_id: Uuid,
    release_id: String,
    template_id: Uuid,
    template_revision: i32,
}

pub(super) async fn add_nodes(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<AddNodes>,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let actor = verified_actor(&app, principal)?;
    let request = GroupRequest {
        subnet_id: input.subnet_id,
        release_id: input.release_id,
        template_id: input.template_id,
        template_revision: input.template_revision,
        desired: input.count,
        revision: None,
    };
    allocate(
        &app,
        actor,
        project,
        cluster,
        None,
        Some(input.request_id),
        request,
    )
    .await
}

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

// Older clients set an absolute target using a name and revision. Node clients
// increment capacity once per request ID. Both use the same locked allocation.
pub(super) async fn reserve_group(
    State(app): State<App>,
    Path((cluster, name)): Path<(Uuid, String)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(request): Json<GroupRequest>,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let actor = verified_actor(&app, principal)?;
    allocate(&app, actor, project, cluster, Some(name), None, request).await
}

async fn allocate(
    app: &App,
    actor: Uuid,
    project: String,
    cluster: Uuid,
    name: Option<String>,
    request_id: Option<Uuid>,
    request: GroupRequest,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let images = available_worker_images(app)
        .remove(&request.subnet_id)
        .unwrap_or_default();
    if name.is_some() && images.is_empty() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "invalid_vks_worker_subnet",
        ));
    }
    task::spawn_blocking(move || {
        let row = crate::storage::connect().map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"))?
            .query_one(
                "SELECT group_id,revision,added FROM vmotter.allocate_vks_nodes($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
                &[&actor,&project,&cluster,&name,&request.subnet_id,&request.release_id,&request.template_id,
                    &request.template_revision,&request.desired,&request.revision,&request_id,&images],
            ).map_err(|error| match error.code().map(postgres::error::SqlState::code) {
                Some("42501") => failure(StatusCode::FORBIDDEN,"managed_vks_operator_required"),
                Some("22023") if name.is_some() => failure(StatusCode::BAD_REQUEST,"invalid_vks_worker_group"),
                Some("22023") => failure(StatusCode::BAD_REQUEST,"invalid_vks_node_spec"),
                Some("P7401") => failure(StatusCode::CONFLICT,"quota_exceeded"),
                Some("P7402") if name.is_some() => failure(StatusCode::CONFLICT,"vks_worker_group_conflict"),
                Some("P7402") => failure(StatusCode::CONFLICT,"vks_node_conflict"),
                Some("P7403") => failure(StatusCode::CONFLICT,"capacity_unavailable"),
                Some("P7405") => failure(StatusCode::CONFLICT,"vks_node_limit"),
                _ => failure(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"),
            })?;
        let result = if let Some(id) = request_id {
            json!({"request_id":id,"node_ids":row.get::<_,Vec<Uuid>>(2)})
        } else {
            json!({"group_id":row.get::<_,Uuid>(0),"revision":row.get::<_,i64>(1)})
        };
        Ok((StatusCode::ACCEPTED,Json(result)))
    }).await.map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE,"capacity_unknown"))?
}

pub(super) const NODE_OPTIONS_SQL: &str = include_str!(concat!(env!("OUT_DIR"), "/vks_node_options.sql"));

pub(super) async fn node_options(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Value>, ApiError> {
    let Ok(actor) = verified_actor(&app, principal) else {
        return Ok(Json(json!({"enabled":false})));
    };
    let images = available_worker_images(&app);
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let row = crate::storage::connect()
            .map_err(internal)?
            .query_opt(
                NODE_OPTIONS_SQL,
                &[&cluster, &project, &actor, &json!(images)],
            )
            .map_err(internal)?;
        Ok(Json(row.map_or_else(
            || json!({"enabled":false}),
            |row| row.get(0),
        )))
    })
    .await
    .map_err(internal)?
}

#[derive(Deserialize)]
pub(super) struct UpdatePath {
    id: Uuid,
    name: Option<String>,
    operation: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RolloutRequest {
    request_id: Uuid,
    group_id: Option<Uuid>,
    node_ids: Option<Vec<Uuid>>,
    revision: i64,
    release_id: String,
    template_id: Uuid,
    template_revision: i32,
}

pub(super) async fn start_rollout(
    State(app): State<App>,
    Path(path): Path<UpdatePath>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<RolloutRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    if !app
        .config
        .managed_vks_executor
        .as_ref()
        .is_some_and(|s| s.accept_requests)
    {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Managed VKS node changes are unavailable.",
        ));
    }
    let images = available_worker_images(&app);
    task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(internal)?;
        schedule_update(&mut db, actor, &project, path, input, &images)
    })
    .await
    .map_err(internal)?
}

fn schedule_update(
    db: &mut postgres::Client,
    actor: Uuid,
    project: &str,
    path: UpdatePath,
    mut input: RolloutRequest,
    images: &BTreeMap<Uuid, Vec<String>>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let UpdatePath {
        id: cluster, name, ..
    } = path;
    match (&name, input.group_id, &mut input.node_ids) {
        (None, None, Some(ids)) if !ids.is_empty() && ids.len() <= 64 => {
            ids.sort_unstable();
            if ids.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err((StatusCode::BAD_REQUEST, "Duplicate VKS node."));
            }
        }
        (Some(_), Some(_), None) => {}
        _ => return Err((StatusCode::BAD_REQUEST, "Invalid VKS node selection.")),
    }
    let mut tx = db.transaction().map_err(internal)?;
    let generation: i64 = tx
        .query_one(
            "SELECT (vmotter.lock_vks_node_scope($1,$2,$3)).generation",
            &[&actor, &project, &cluster],
        )
        .map_err(
            |error| match error.code().map(postgres::error::SqlState::code) {
                Some("42501") => (StatusCode::FORBIDDEN, "A managed VKS operator is required."),
                Some("P7403") => (StatusCode::NOT_FOUND, "Managed VKS cluster not found."),
                _ => internal(error),
            },
        )?
        .get(0);
    let accepted = (
        StatusCode::ACCEPTED,
        Json(json!({"operation_id":input.request_id})),
    );
    if let Some(previous) = tx.query_opt(
        "SELECT w.cluster_id=$2 AND w.actor_id=$3 AND w.group_revision=$4 AND w.release_id=$5
             AND w.template_id=$6 AND w.template_revision=$7 AND w.requested_nodes IS NOT DISTINCT FROM $8
             AND ($9::uuid IS NULL OR (g.id=$9 AND g.name=$10))
         FROM vmotter.vks_managed_worker_rollouts w JOIN vmotter.vks_worker_groups g ON g.id=w.group_id
         WHERE w.id=$1",
        &[&input.request_id,&cluster,&actor,&input.revision,&input.release_id,&input.template_id,
          &input.template_revision,&input.node_ids,&input.group_id,&name],
    ).map_err(internal)? {
        return if previous.get::<_,bool>(0) { Ok(accepted) } else {
            Err((StatusCode::CONFLICT,"The rollout request ID is already in use."))
        };
    }
    // Resolve the internal group only under the cluster lock. A replacement or
    // resize since the user reviewed the node list invalidates the whole update.
    let group = tx
        .query_opt(
            "SELECT g.id,g.subnet_id
         FROM vmotter.vks_worker_groups g
         WHERE g.cluster_id=$1 AND g.project_id=$2 AND g.revision=$3 AND g.release_id<>$4
           AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL
           AND ((g.id=$5 AND g.name=$6) OR ($7::uuid[] IS NOT NULL AND
                $7=(SELECT array_agg(n.id ORDER BY n.id) FROM vmotter.vks_node_health n
                    WHERE n.group_id=g.id
                    HAVING count(*)=g.desired_count AND bool_and(n.confirmed_ready IS TRUE))))
         FOR UPDATE OF g",
            &[
                &cluster,
                &project,
                &input.revision,
                &input.release_id,
                &input.group_id,
                &name,
                &input.node_ids,
            ],
        )
        .map_err(internal)?
        .ok_or((
            StatusCode::CONFLICT,
            "Refresh the nodes and choose a different release.",
        ))?;
    let group_id: Uuid = group.get(0);
    let available = images
        .get(&group.get::<_, Uuid>(1))
        .cloned()
        .unwrap_or_default();
    let inserted = tx.execute(
        "INSERT INTO vmotter.vks_managed_worker_rollouts
             (id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision,requested_nodes,control_plane_upgrade_id)
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$11,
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
        &[&input.request_id,&cluster,&group_id,&actor,&generation,&input.revision,
            &input.release_id,&input.template_id,&input.template_revision,&available,&input.node_ids],
    ).map_err(internal)?;
    if inserted != 1 {
        return Err((
            StatusCode::CONFLICT,
            "Choose an available release with the same node size and no active maintenance.",
        ));
    }
    tx.commit().map_err(internal)?;
    Ok(accepted)
}

pub(super) async fn cancel_rollout(
    Path(UpdatePath {
        id: cluster,
        name,
        operation,
    }): Path<UpdatePath>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<StatusCode, ApiError> {
    let Some(Extension(auth::Principal(actor))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    task::spawn_blocking(move || -> Result<_,ApiError> {
        let changed = crate::storage::connect().map_err(internal)?.execute(
            "UPDATE vmotter.vks_managed_worker_rollouts w SET state='cancelled',updated_at=now()
             FROM vmotter.vks_worker_groups g JOIN vmotter.project_members m ON m.project_id=g.project_id AND m.role='operator'
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE w.id=$1 AND w.cluster_id=$2 AND w.group_id=g.id AND g.cluster_id=w.cluster_id AND ($3::text IS NULL OR g.name=$3) AND g.project_id=$4 AND m.user_id=$5
               AND w.state IN ('waiting','cancelled') AND w.replacement IS NULL",
            &[&operation,&cluster,&name,&project,&actor],
        ).map_err(internal)?;
        if changed!=1 { return Err((StatusCode::CONFLICT,"This node update cannot be cancelled.")); }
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
            "SELECT r.id,g.subnet_id,l.image,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib,l.image_sha256,
                    ARRAY(SELECT h.worker_name FROM vmotter.subnets s
                          JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
                          JOIN vmotter.fleet_hosts h ON h.site_id=site.id
                          WHERE s.id=g.subnet_id AND NOT EXISTS (
                              SELECT 1 FROM vmotter.jobs j WHERE j.host=h.worker_name AND j.status IN ('queued','running'))
                          ORDER BY (SELECT count(*) FROM vmotter.vks_worker_reservations used
                                    JOIN vmotter.vks_worker_groups grp ON grp.id=used.group_id
                                    WHERE grp.cluster_id=g.cluster_id AND used.fleet_host_id=h.id
                                      AND used.state <> 'released'), h.worker_name) AS ranked_hosts
             FROM vmotter.vks_worker_reservations r
             JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
             JOIN vmotter.vks_worker_releases l ON l.id=coalesce(r.rollout_release_id,g.release_id) AND l.enabled
             JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
             WHERE r.state='awaiting_host' AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id) AND g.subnet_id=ANY($1)
               AND c.desired_state='present' AND c.observed_state='ready'
             ORDER BY r.created_at,r.id", &[&subnets],
        )?;
        let candidates = rows.into_iter().map(|row| {
            (row.get::<_,Uuid>(0),row.get::<_,Uuid>(1),row.get::<_,String>(2),jobs::vm_size(&row),row.get::<_,Vec<String>>("ranked_hosts"),row.get::<_,String>("image_sha256"))
        }).collect::<Vec<_>>();
        Ok((candidates,crate::compute::allocation::worker_cpu_allocations()?))
    }).await??;
    let mut capacity = BTreeMap::new();
    for (reservation, subnet, image, size, hosts, digest) in candidates {
        let Some(profile) = app.config.managed_subnets.get(&subnet) else {
            continue;
        };
        for host in hosts {
            let Some(profile) = profile.assigned(&host, true) else { continue };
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
            if !capacity.contains_key(&profile.worker) {
                let live = capacity::probe_worker_capacity(&app.config, profile.worker.clone(), percent).await;
                capacity.insert(profile.worker.clone(), live.capacity);
            }
            if !capacity[&profile.worker].as_ref().is_some_and(|room| room.fits(size))
                || execution::check_worker_storage(&app.config, worker, size)
                    .await
                    .is_err()
            {
                continue;
            }

            if profile.discovered {
                let Some(path) = worker.images[&image].to_str() else { continue };
                let ready = worker_transport::worker_command(
                    &app.config, worker, &[
                        "vks-placement-ready", &profile.bridge,
                        profile.overlay_interface.as_deref().unwrap_or_default(),
                        worker.management_network.as_deref().unwrap_or_default(),
                        path, &digest,
                    ], 30,
                ).await;
                if !matches!(ready, Ok(bytes) if bytes == b"ready\n") {
                    continue;
                }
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
        let idle: Uuid = db.query_one(
            "SELECT group_id FROM vmotter.reserve_vks_worker_group($1,'rollout',$2,'idle',$3,'source',$4,1,0,NULL)",
            &[&actor,&cluster,&subnet,&template],
        )?.get(0);
        let old_uid = Uuid::new_v4();
        let original: Uuid = db.query_one(
            "UPDATE vmotter.vks_worker_reservations SET state='ready',node_uid=$2 WHERE group_id=$1 RETURNING id",
            &[&group,&old_uid],
        )?.get(0);
        let rollout = Uuid::new_v4();
        let update = |db: &mut postgres::Client, request_id: Uuid, ids: Vec<Uuid>| {
            schedule_update(
                db,
                actor,
                "rollout",
                UpdatePath {
                    id: cluster,
                    name: None,
                    operation: None,
                },
                RolloutRequest {
                    request_id,
                    node_ids: Some(ids),
                    group_id: None,
                    revision: 1,
                    release_id: "target".into(),
                    template_id: template,
                    template_revision: 1,
                },
                &[(subnet, vec!["fixture".to_string()])].into(),
            )
        };
        assert_eq!(
            update(&mut db, rollout, vec![original, original])
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            update(&mut db, rollout, vec![original, Uuid::new_v4()])
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            update(&mut db, rollout, vec![original]).unwrap_err().0,
            StatusCode::CONFLICT
        );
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
        observe(&mut db, json!([old]))?;
        assert_eq!(
            update(&mut db, rollout, vec![original, Uuid::new_v4()])
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            update(&mut db, rollout, vec![original]).unwrap().0,
            StatusCode::ACCEPTED
        );
        tick(&mut db)?;
        assert_eq!(reason(&mut db)?.as_deref(),Some("surge_budget_unavailable"));
        db.execute("UPDATE vmotter.project_compute_quotas SET vm_limit=2 WHERE project_id='rollout'",&[])?;
        // A different profile must not take the slot needed by the replacement.
        let request = Uuid::new_v4();
        let add_sql = "SELECT added FROM vmotter.allocate_vks_nodes(
            $1,'rollout',$2,NULL,$3,'target',$4,1,1,NULL,$5,ARRAY['fixture'])";
        let add = db.query_one(add_sql, &[&actor, &cluster, &subnet, &template, &request]);
        assert_eq!(add.unwrap_err().code().unwrap().code(), "P7402");
        for id in [group, idle] {
            let resize = db.execute(
                "UPDATE vmotter.vks_worker_groups SET desired_count=desired_count+1 WHERE id=$1",
                &[&id],
            );
            assert_eq!(resize.unwrap_err().code().unwrap().code(), "P7402");
        }
        tick(&mut db)?;
        let replacement: Uuid = db.query_one(
            "SELECT replacement FROM vmotter.vks_managed_worker_rollouts WHERE id=$1 AND state='joining' AND victim=$2",
            &[&rollout,&original],
        )?.get(0);
        assert_eq!(
            update(&mut db, rollout, vec![original]).unwrap().0,
            StatusCode::ACCEPTED
        );
        assert_eq!(
            update(&mut db, rollout, vec![replacement]).unwrap_err().0,
            StatusCode::CONFLICT
        );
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

        // A rejected request has not consumed its identifier or the extra slot.
        let mut tx = db.transaction()?;
        let added: Vec<Uuid> = tx
            .query_one(add_sql, &[&actor, &cluster, &subnet, &template, &request])?
            .get(0);
        assert_eq!(added.len(), 1);
        tx.rollback()?;

        // Later changes to the membership must not label new nodes as updated.
        let history = |db: &mut postgres::Client| -> Result<Value> {
            Ok(db
                .query_one(
                    include_str!(concat!(env!("OUT_DIR"), "/vks_nodes.sql")),
                    &[&cluster, &"rollout", &actor],
                )?
                .get(0))
        };
        assert_eq!(
            history(&mut db)?["updates"][0]["rollout"]["state"],
            "succeeded"
        );
        db.execute(
            "UPDATE vmotter.vks_worker_groups SET revision=revision+1 WHERE id=$1",
            &[&group],
        )?;
        assert!(history(&mut db)?["updates"][0]["rollout"].is_null());
        let failing = Uuid::new_v4();
        db.execute(
            "INSERT INTO vmotter.vks_managed_worker_rollouts(id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision)
             VALUES ($1,$2,$3,$4,1,3,'source',$5,1)", &[&failing,&cluster,&group,&actor,&template],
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
