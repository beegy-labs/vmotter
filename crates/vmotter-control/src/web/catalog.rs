use super::*;

fn supports_image(config: &Config, image: &str) -> bool {
    config.workers.iter().any(|(name, worker)| {
        worker.images.contains_key(image)
            && (config.dns.is_none()
                || worker.network.is_some()
                || config.managed_subnets.values().any(|subnet| &subnet.worker == name))
    })
}

pub(super) async fn list_all_templates() -> Result<Json<Vec<templates::Template>>, ApiError> {
    let list = task::spawn_blocking(|| templates::list(true))
        .await
        .map_err(internal)?;
    Ok(Json(list.map_err(internal)?))
}

fn monitoring_image(config: &Config, image: &str) -> bool {
    config
        .monitoring
        .as_ref()
        .is_some_and(|settings| settings.reserves(image))
}

pub(super) fn worker_image(config: &Config, image: &str) -> bool {
    config
        .worker_releases
        .values()
        .any(|release| release.image == image)
}
pub(super) async fn list_worker_templates(
    State(app): State<App>,
) -> Result<Json<Vec<templates::Template>>, ApiError> {
    scoped_templates(app, true).await
}
pub(super) async fn list_enabled_templates(
    State(app): State<App>,
) -> Result<Json<Vec<templates::Template>>, ApiError> {
    scoped_templates(app, false).await
}
pub(super) fn available(config: &Config, template: &templates::Template, workers: bool) -> bool {
    template.enabled
        && supports_image(config, &template.image)
        && worker_image(config, &template.image) == workers
        && !monitoring_image(config, &template.image)
}

async fn scoped_templates(
    app: App,
    workers: bool,
) -> Result<Json<Vec<templates::Template>>, ApiError> {
    let list = task::spawn_blocking(|| templates::list(false))
        .await
        .map_err(internal)?;
    Ok(Json(
        list.map_err(internal)?
            .into_iter()
            .filter(|template| available(&app.config, template, workers))
            .collect(),
    ))
}

pub(super) async fn create_template(
    State(app): State<App>,
    Json(input): Json<templates::TemplateInput>,
) -> Result<Json<templates::Template>, ApiError> {
    save_template(&app.config, None, input).await
}

pub(super) async fn update_template(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<templates::TemplateInput>,
) -> Result<Json<templates::Template>, ApiError> {
    save_template(&app.config, Some(id), input).await
}

async fn save_template(
    config: &Config,
    id: Option<Uuid>,
    mut input: templates::TemplateInput,
) -> Result<Json<templates::Template>, ApiError> {
    input.name = input.name.trim().to_owned();
    let size = VmSize {
        vcpus: input.vcpus,
        memory_mib: input.memory_mib,
        root_disk_gib: input.root_disk_gib,
        data_disk_gib: input.data_disk_gib,
    };
    if input.name.is_empty()
        || input.name.chars().count() > 48
        || input.name.chars().any(char::is_control)
        || size.validate().is_err()
        || !input.memory_mib.is_multiple_of(1024)
        || (input.enabled && !supports_image(config, &input.image))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a template name, a supported image, and valid CPU, memory, and disk values.",
        ));
    }
    let template = task::spawn_blocking(move || templates::save(id, input))
        .await
        .map_err(internal)?
        .map_err(|error| unique_conflict(error, "A template with this name already exists."))?
        .ok_or((StatusCode::NOT_FOUND, "Instance template not found."))?;
    Ok(Json(template))
}
