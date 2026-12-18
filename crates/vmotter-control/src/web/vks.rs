use super::*;

pub(super) async fn worker_cluster_status(State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Json<Value> {
    let Some(cluster) = &app.config.worker_cluster else {
        return Json(serde_json::json!({ "configured": false, "worker_join_enabled": false }));
    };
    let version = cluster
        .version()
        .await
        .inspect_err(|error| eprintln!("VMOtter Kubernetes worker cluster: {error:#}"))
        .ok();
    if project != jobs::DEFAULT_PROJECT {
        return Json(serde_json::json!({"configured": true, "reachable":version.is_some()}));
    }
    let mut status = serde_json::json!({
        "configured": true,
        "worker_join_enabled": app.worker_join_enabled(),
        "endpoint": app.config.kubernetes_edge,
        "project_access": app.config.project_access.is_some(),
        "reachable": version.is_some(),
        "node_pool": cluster.node_pool,
    });
    if let Some(version) = version {
        status["version"] = serde_json::json!(version.git_version);
    }
    Json(status)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesiredWorkerGroup {
    subnet_id: Option<Uuid>,
    release_id: String,
    template_id: Uuid,
    template_revision: i32,
    desired_count: i32,
}

#[derive(Deserialize)]
pub(super) struct GroupQuery {
    group: Option<String>,
    #[serde(default)]
    create: bool,
}
impl GroupQuery {
    fn name(self) -> Result<String, ApiError> {
        let name = self.group.unwrap_or_else(|| "default".into());
        if name.len() > 63 || name.contains('.') || !vmotter_edge::valid_hostname(&name) {
            return Err((StatusCode::BAD_REQUEST, "Invalid worker group name."));
        }
        Ok(name)
    }
}

pub(super) async fn list_groups(
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Vec<Value>>, ApiError> {
    task::spawn_blocking(move || worker_group::list(&project))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

pub(super) async fn get_worker_group(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Value>, ApiError> {
    let name = query.name()?;
    let scoped = project != jobs::DEFAULT_PROJECT;
    let configured = app.worker_join_enabled() && (project == jobs::DEFAULT_PROJECT
        || app.config.project_access.as_ref().is_some_and(|settings| !settings.worker_vpcs.is_empty()));
    let group = task::spawn_blocking(move || worker_group::status(&project, &name))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let releases: &worker_releases::Catalog = &app.config.worker_releases;
    let upgrade_targets = group
        .group
        .as_ref()
        .map(|current| {
            releases
                .keys()
                .filter(|candidate| {
                    worker_releases::rollout_stages(releases, &current.release_id, candidate)
                        .is_ok_and(|stages| !stages.is_empty())
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut state = serde_json::to_value(group).map_err(internal)?;
    if scoped && let Some(nodes) = state["nodes"].as_array_mut() {
        for node in nodes {
            node["host"] = Value::Null;
            if let Some(vm) = node["result"]["id"].as_str() {
                node["result"] = serde_json::json!({"id":vm});
            } else { node["result"] = Value::Null; }
            for field in ["worker_node_error", "deletion_error", "error"] {
                let safe_message = field == "worker_node_error"
                    && node[field] == ssh::WORKER_BOOTSTRAP_CONFLICT;
                if !node[field].is_null() && !safe_message {
                    node[field] = serde_json::json!("Worker operation failed.");
                }
            }
        }
    }
    Ok(Json(serde_json::json!({
        "state": state,
        "releases": releases,
        "upgrade_targets": upgrade_targets,
        "configured": configured,
    })))
}

#[derive(Deserialize)]
pub(super) struct WorkerUpgradeTarget {
    release_id: String,
}

pub(super) async fn get_worker_rollout(
    Query(query): Query<GroupQuery>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Option<worker_rollout::Rollout>>, ApiError> {
    let name = query.name()?;
    task::spawn_blocking(move || {
        worker_rollout::latest(&project, &name)
            .map(|run| run.map(|run| run.for_project(&project)))
    })
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

pub(super) async fn resume_worker_rollout(Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<StatusCode, ApiError> {
    if task::spawn_blocking(move || worker_rollout::resume(id, &project))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Active worker update not found."))
    }
}

pub(super) async fn start_worker_rollout(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(target): Json<WorkerUpgradeTarget>,
) -> Result<Json<worker_rollout::Rollout>, ApiError> {
    app.require_worker_join()?;
    let config = app.config.clone();
    let name = query.name()?;
    if project != jobs::DEFAULT_PROJECT {
        let (owner, group_name) = (project.clone(), name.clone());
        let subnet = task::spawn_blocking(move || worker_group::status(&owner, &group_name)).await
            .map_err(internal)?.map_err(internal)?.group.and_then(|group| group.subnet_id)
            .ok_or((StatusCode::NOT_FOUND, "VKS worker group not found."))?;
        verify_project_worker_network(&app, &project, subnet).await?;
    }
    task::spawn_blocking(move || {
        worker_rollout::start(&config.worker_releases, &target.release_id, &project, &name)
            .map(|run| run.for_project(&project))
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(|error| {
        eprintln!("VMOtter worker rollout: {error:#}");
        (
            StatusCode::CONFLICT,
            "Check worker readiness and the available upgrade path.",
        )
    })
}

pub(super) async fn worker_upgrade_plan(
    State(app): State<App>,
    Query(target): Query<WorkerUpgradeTarget>,
    Query(query): Query<GroupQuery>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Vec<String>>, ApiError> {
    let name = query.name()?;
    let state = task::spawn_blocking(move || worker_group::status(&project, &name))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let group = state
        .group
        .ok_or((StatusCode::CONFLICT, "Configure the worker group first."))?;
    worker_releases::rollout_stages(
        &app.config.worker_releases,
        &group.release_id,
        &target.release_id,
    )
    .map(Json)
    .map_err(|error| {
        eprintln!("VMOtter worker upgrade plan: {error:#}");
        (
            StatusCode::CONFLICT,
            "Publish a compatible worker release for each version along the update path.",
        )
    })
}

pub(super) async fn delete_worker_group(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<StatusCode, ApiError> {
    if query.group.is_none() {
        return Err((StatusCode::BAD_REQUEST, "Specify the worker group name."));
    }
    let name = query.name()?;
    app.require_worker_join()?;
    retirement_response(task::spawn_blocking(move || worker_group::retire(&project, &name))
        .await.map_err(internal)?.map_err(internal)?)
}

/// The shared Kubernetes control plane is installed and owned by the operator.
pub(super) async fn delete_project_workers(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<StatusCode, ApiError> {
    app.require_worker_join()?;
    retirement_response(task::spawn_blocking(move || worker_group::request_retirement(&project, None))
        .await.map_err(internal)?.map_err(internal)?)
}

fn retirement_response(result: worker_group::Retirement) -> Result<StatusCode, ApiError> {
    match result {
        worker_group::Retirement::Retired => Ok(StatusCode::NO_CONTENT),
        worker_group::Retirement::Pending => Ok(StatusCode::ACCEPTED),
        worker_group::Retirement::Missing => Err((StatusCode::NOT_FOUND, "VKS worker group not found.")),
        worker_group::Retirement::InUse => Err((StatusCode::CONFLICT, "Finish the worker update before deleting.")),
    }
}

pub(super) async fn set_worker_group(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(input): Json<DesiredWorkerGroup>,
) -> Result<StatusCode, ApiError> {
    app.require_worker_join()?;
    let create = query.create;
    if create && query.group.is_none() {
        return Err((StatusCode::BAD_REQUEST, "Specify the worker group name."));
    }
    let name = query.name()?;
    if create && worker_group::reserved_name(&project, &name) {
        let message = if name == "default" {
            "Choose a worker group name other than default."
        } else {
            "This worker group name is reserved."
        };
        return Err((StatusCode::BAD_REQUEST, message));
    }
    let scoped = project != jobs::DEFAULT_PROJECT;
    if scoped && (input.subnet_id.is_none() || !crate::identity::project_accounts::valid_slug(&name)) {
        return Err((StatusCode::BAD_REQUEST, "Choose a worker group name and a VKS subnet in this project."));
    }
    let placement = if let Some(subnet) = input.subnet_id {
        let worker = super::managed_network::vks_worker(&app.config, subnet).ok_or((
            StatusCode::CONFLICT,
            "VKS requires an Edge-managed data subnet and a separate Worker management network.",
        ))?;
        if scoped {
            verify_project_worker_network(&app, &project, subnet).await?;
        } else { super::project_gateway::verified_node_port(&app, subnet).await.map_err(|error| {
            eprintln!("VMOtter VKS subnet {subnet}: {error:#}");
            (StatusCode::CONFLICT, "Apply the Cilium profile and configure the VKS Gateway before using this data subnet.")
        })?; }
        Some((subnet, worker.to_owned()))
    } else { None };
    if input.desired_count < 0 || (create && input.desired_count == 0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a published worker release and a valid node count.",
        ));
    }
    let image = app
        .config
        .worker_releases
        .get(&input.release_id)
        .ok_or((
            StatusCode::BAD_REQUEST,
            "Choose a published worker release.",
        ))?
        .image
        .clone();
    if let Some((_, worker)) = &placement
        && !app
            .config
            .workers
            .get(worker)
            .is_some_and(|node| node.images.contains_key(&image))
    {
        return Err((
            StatusCode::CONFLICT,
            "Install the selected worker release image on the Worker assigned to this data subnet.",
        ));
    }
    let applied = task::spawn_blocking(move || {
        worker_group::set_desired(
            &project,
            &name,
            create,
            &input.release_id,
            &image,
            input.template_id,
            input.template_revision,
            input.desired_count,
            placement,
            &app.config.reserved_networks,
        )
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if !applied {
        return Err((
            StatusCode::CONFLICT,
            "Check the template revision and data network. Worker removal and release changes require a rollout.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn verify_project_worker_network(app: &App, project: &str, subnet: Uuid) -> Result<(), ApiError> {
    super::vks_network::verify(app, subnet, Some(project)).await.map_err(|error| {
        eprintln!("VMOtter project VKS subnet {subnet}: {error:#}");
        (StatusCode::CONFLICT, "Verify the VKS data subnet and the project policies before provisioning workers.")
    })
}

pub(super) async fn list_worker_releases(State(app): State<App>) -> Json<worker_releases::Catalog> {
    Json(app.config.worker_releases.clone())
}

pub(super) async fn kubeconfig(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .ok_or((StatusCode::CONFLICT, "Kubernetes is not configured."))?;
    let edge = app.config.kubernetes_edge.as_deref().ok_or((
        StatusCode::CONFLICT,
        "Configure the Kubernetes edge endpoint.",
    ))?;
    cluster
        .reader_config(edge)
        .await
        .map(Json)
        .map_err(internal)
}
