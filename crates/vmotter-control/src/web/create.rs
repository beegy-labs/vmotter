use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateRequest {
    subnet_id: Option<Uuid>,
    request_id: Uuid,
    template_id: Uuid,
    template_revision: i32,
    name: String,
    #[serde(default)]
    internal_only: bool,
    #[serde(default)]
    publish_http: bool,
    #[serde(default)]
    public_http_port: Option<u16>,
}

pub(super) async fn create_job(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(input): Json<CreateRequest>,
) -> Result<Json<Job>, ApiError> {
    if project != jobs::DEFAULT_PROJECT && input.subnet_id.is_none() {
        return Err((StatusCode::BAD_REQUEST, "Select a subnet in this project."));
    }
    let assigned_worker = input
        .subnet_id
        .map(|subnet| {
            app.config
                .managed_subnets
                .get(&subnet)
                .map(|settings| settings.worker.clone())
                .ok_or((
                    StatusCode::CONFLICT,
                    "This managed subnet is unavailable for VM placement.",
                ))
        })
        .transpose()?;
    let internal_only = input.internal_only || assigned_worker.is_some();
    if assigned_worker.is_some() && input.publish_http {
        return Err((
            StatusCode::CONFLICT,
            "Managed isolated subnets cannot publish public HTTPS.",
        ));
    }
    let request_id = input.request_id;
    let subnet_id = input.subnet_id;
    let existing_name = input.name.clone();
    let owner = project.clone();
    let previous = task::spawn_blocking(move || -> Result<_, ApiError> {
        let Some(job) = jobs::get_by_request(request_id).map_err(internal)? else {
            return Ok(None);
        };
        let conflict = (
            StatusCode::CONFLICT,
            "This request already created a different instance.",
        );
        if job.project_id != owner
            || job.worker_release_id.is_some()
            || job.worker_group_id.is_some()
            || job.monitoring_slot.is_some()
        {
            return Err(conflict);
        }
        if job.template_id != Some(input.template_id)
            || job.name != existing_name
            || job.internal_only != internal_only
            || !managed_network::same_subnet(&job, subnet_id).map_err(internal)?
            || job.public_http_port.is_some() != input.publish_http
            || (input.publish_http
                && input.public_http_port.is_some()
                && job.public_http_port != input.public_http_port.map(i32::from))
        {
            return Err(conflict);
        }
        Ok(Some(job))
    })
    .await
    .map_err(internal)??;
    if let Some(job) = previous {
        enqueue(app, &job);
        return Ok(Json(job));
    }
    if private_balancer_suffix(&app.config).is_some() && input.name.starts_with("lb-") {
        return Err((
            StatusCode::BAD_REQUEST,
            "The lb- prefix is reserved for private load balancers.",
        ));
    }
    let template_id = input.template_id;
    let template = task::spawn_blocking(move || templates::get(template_id))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .filter(|template| catalog::available(&app.config, template, false))
        .ok_or((
            StatusCode::CONFLICT,
            "This template is no longer available. Refresh the template list.",
        ))?;
    if template.revision != input.template_revision {
        return Err((
            StatusCode::CONFLICT,
            "This template changed. Refresh the template list.",
        ));
    }
    if let Some(host) = &assigned_worker
        && !app
            .config
            .workers
            .get(host)
            .is_some_and(|worker| worker.images.contains_key(&template.image))
    {
        return Err((
            StatusCode::CONFLICT,
            "The subnet worker does not have this VM image.",
        ));
    }
    if assigned_worker.is_none()
        && input.internal_only
        && (input.publish_http
            || !app.config.workers.values().any(|worker| {
                worker.network.is_some()
                    && worker.internal_only_gateway.is_some()
                    && worker.images.contains_key(&template.image)
            }))
    {
        return Err((
            StatusCode::CONFLICT,
            "Internal-only VMs require a compatible worker and cannot publish public HTTPS.",
        ));
    }
    if !vmotter_worker::valid_vm_name(&input.name) || input.name.ends_with('-') {
        return Err((StatusCode::BAD_REQUEST, "Enter a valid VM name."));
    }
    if input.public_http_port == Some(0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter an HTTP port between 1 and 65535.",
        ));
    }
    let config = app.config.clone();
    let (enabled, default_port, public_zone) = task::spawn_blocking(move || -> Result<_> {
        let (enabled, default_port) = crate::networking::settings::domain_settings()?;
        Ok((enabled, default_port, public_zone(&config)?))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if input.publish_http
        && (!enabled
            || public_zone.is_none()
            || public_zone != app.config.cloudflare_zone
            || !app.config.public_vm_https)
    {
        return Err((
            StatusCode::CONFLICT,
            "Configure HTTPS for the public VM namespace before publishing.",
        ));
    }
    let options = jobs::LaunchOptions {
        project_id: Some(project),
        subnet_id: None,
        lan: false,
        internal_only,
        template_id: Some(template.id),
        worker_release_id: None,
        worker_group_id: None,
        monitoring_slot: None,
        public_zone: if internal_only { None } else { public_zone },
        gateway_hostnames: app.config.project_gateway.iter()
            .flat_map(|gateway| gateway.hostnames()).map(str::to_owned).collect(),
        public_http_port: input
            .publish_http
            .then_some(input.public_http_port.unwrap_or(default_port)),
    };
    let config = Arc::clone(&app.config);
    let job = task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let job = jobs::queue_sized_in(
            &mut tx,
            input.request_id,
            assigned_worker.as_deref(),
            &input.name,
            &template.image,
            template.size,
            options,
        )
        .map_err(|error| {
            if error.is::<crate::compute::quota::Exceeded>() {
                return (
                    StatusCode::CONFLICT,
                    "The project compute quota was exceeded.",
                );
            }
            unique_conflict(
                error,
                "The instance's private or public DNS name is already assigned.",
            )
        })?;
        let job = if let (Some(subnet), Some(worker)) = (subnet_id, assigned_worker) {
            managed_network::attach_port(
                &mut tx,
                &job,
                subnet,
                input.request_id,
                &worker,
                &config.reserved_networks,
            )?
        } else {
            job
        };
        tx.commit().map_err(internal)?;
        Ok(job)
    })
    .await
    .map_err(internal)??;
    enqueue(app, &job);
    Ok(Json(job))
}
