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
    Json(input): Json<CreateRequest>,
) -> Result<Json<Job>, ApiError> {
    internal_network::require_legacy_placement(input.subnet_id)?;
    let request_id = input.request_id;
    let previous = task::spawn_blocking(move || jobs::get_by_request(request_id))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if let Some(job) = previous {
        if job.template_id != Some(input.template_id)
            || job.name != input.name
            || job.internal_only != input.internal_only
            || job.public_http_port.is_some() != input.publish_http
            || (input.publish_http
                && input.public_http_port.is_some()
                && job.public_http_port != input.public_http_port.map(i32::from))
        {
            return Err((
                StatusCode::CONFLICT,
                "This request already created a different instance.",
            ));
        }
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
    if input.internal_only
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
        lan: false,
        internal_only: input.internal_only,
        template_id: Some(template.id),
        worker_release_id: None,
        worker_group_id: None,
        monitoring_slot: None,
        public_zone: if input.internal_only {
            None
        } else {
            public_zone
        },
        public_http_port: input
            .publish_http
            .then_some(input.public_http_port.unwrap_or(default_port)),
    };
    let job = task::spawn_blocking(move || {
        jobs::queue_sized(
            input.request_id,
            None,
            &input.name,
            &template.image,
            template.size,
            options,
        )
    })
    .await
    .map_err(internal)?
    .map_err(|error| {
        unique_conflict(
            error,
            "The instance's private or public DNS name is already assigned.",
        )
    })?;
    enqueue(app, &job);
    Ok(Json(job))
}
