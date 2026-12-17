use super::*;

#[derive(Serialize)]
pub(super) struct DomainSettings {
    private_suffix: Option<String>,
    cloudflare_zone: Option<String>,
    public_zone: Option<String>,
    default_dns_region: Option<String>,
    cloudflare_enabled: bool,
    public_vm_https: bool,
    http_port: u16,
    private_load_balancers: bool,
    internal_only_available: bool,
}

pub(super) fn private_balancer_suffix(config: &Config) -> Option<&str> {
    config
        .dns
        .as_ref()
        .filter(|dns| dns.load_balancer_address.is_some())
        .map(|dns| dns.suffix.as_str())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DomainDefaults {
    cloudflare_enabled: bool,
    #[serde(default)]
    http_port: Option<u16>,
}

pub(super) fn public_zone(config: &Config) -> Result<Option<String>> {
    Ok(cloudflare::selected_zone()?.or_else(|| config.cloudflare_zone.clone()))
}

pub(super) async fn cloudflare_settings(
    State(app): State<App>,
) -> Result<Json<cloudflare::Settings>, ApiError> {
    task::spawn_blocking(move || cloudflare::Integration::view(app.cloudflare.as_deref()))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

pub(super) async fn cloudflare_zones(
    State(app): State<App>,
    Json(input): Json<cloudflare::VerifyRequest>,
) -> Result<Json<Vec<cloudflare::Zone>>, ApiError> {
    let integration = app.cloudflare.ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Cloudflare DNS is disabled.",
    ))?;
    task::spawn_blocking(move || integration.verify(input))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(|error| {
            eprintln!("VMOtter could not list Cloudflare zones: {error:#}");
            (
                StatusCode::BAD_REQUEST,
                "Check the Cloudflare token and Zone Read permission.",
            )
        })
}

pub(super) async fn save_cloudflare(
    State(app): State<App>,
    Json(input): Json<cloudflare::SaveRequest>,
) -> Result<StatusCode, ApiError> {
    let integration = app.cloudflare.clone().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Cloudflare DNS is disabled.",
    ))?;
    let reconciler = integration.clone();
    let saved = task::spawn_blocking(move || integration.save(input))
        .await
        .map_err(internal)?
        .map_err(|error| {
            eprintln!("VMOtter could not save Cloudflare DNS settings: {error:#}");
            (
                StatusCode::BAD_REQUEST,
                "Could not save Cloudflare DNS settings. Check the zone and token permissions.",
            )
        })?;
    if !saved {
        return Err((
            StatusCode::CONFLICT,
            "Cloudflare DNS is syncing. Try again shortly.",
        ));
    }
    task::spawn_blocking(move || {
        if let Err(error) = reconciler.sync(app.config.dns.as_ref(), app.gateway_dns(), false) {
            eprintln!("VMOtter could not sync Cloudflare DNS: {error:#}");
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn domain_settings(
    State(app): State<App>,
) -> Result<Json<DomainSettings>, ApiError> {
    task::spawn_blocking(move || -> Result<DomainSettings> {
        let (enabled, http_port) = crate::networking::settings::domain_settings()?;
        let public_zone = public_zone(&app.config)?;
        Ok(DomainSettings {
            private_suffix: app.config.dns.as_ref().map(|dns| dns.suffix.clone()),
            cloudflare_zone: app.config.cloudflare_zone.clone(),
            cloudflare_enabled: enabled && app.config.cloudflare_zone.is_some(),
            public_vm_https: app.config.public_vm_https
                && public_zone == app.config.cloudflare_zone,
            public_zone,
            default_dns_region: crate::networking::settings::default_dns_region()?,
            http_port,
            private_load_balancers: private_balancer_suffix(&app.config).is_some(),
            internal_only_available: app
                .config
                .workers
                .values()
                .any(|worker| worker.network.is_some() && worker.internal_only_gateway.is_some()),
        })
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(internal)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegionSettings {
    region: String,
}

pub(super) async fn save_dns_region(
    State(app): State<App>,
    Json(input): Json<RegionSettings>,
) -> Result<StatusCode, ApiError> {
    let region = input.region.trim().to_owned();
    if !crate::dns::valid_region(&region) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a lowercase DNS label for the region.",
        ));
    }
    let gateway_names: Vec<_> = app.config.project_gateway.iter()
        .flat_map(|gateway| gateway.hostnames()).map(str::to_owned).collect();
    task::spawn_blocking(move || crate::networking::settings::save_dns_region(&region, &gateway_names))
        .await
        .map_err(internal)?
        .map_err(|error| {
            if error.is::<edge::GatewayHostnameConflict>() {
                super::edge_routes::GATEWAY_HOSTNAME_CONFLICT
            } else {
                internal(error)
            }
        })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegionIngress {
    address: Option<IpAddr>,
}

pub(super) async fn save_regional_ingress(
    State(app): State<App>,
    Path(region): Path<String>,
    Json(input): Json<RegionIngress>,
) -> Result<StatusCode, ApiError> {
    if !crate::dns::valid_region(&region)
        || input
            .address
            .is_some_and(|ip| !cloudflare::valid_ingress(ip))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a valid region and a public IP address.",
        ));
    }
    task::spawn_blocking(move || -> Result<()> {
        crate::networking::settings::save_regional_ingress(&region, input.address)?;
        if let Some(integration) = &app.cloudflare
            && let Err(error) = integration.sync(app.config.dns.as_ref(), app.gateway_dns(), false)
        {
            eprintln!("VMOtter could not sync Cloudflare DNS: {error:#}");
        }
        Ok(())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn save_domain_settings(
    State(app): State<App>,
    Json(input): Json<DomainDefaults>,
) -> Result<StatusCode, ApiError> {
    if input.cloudflare_enabled && app.config.cloudflare_zone.is_none() {
        return Err((
            StatusCode::CONFLICT,
            "Set up a Cloudflare tunnel and zone first.",
        ));
    }
    if input.http_port == Some(0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter an HTTP port between 1 and 65535.",
        ));
    }
    task::spawn_blocking(move || {
        crate::networking::settings::save_domain_settings(input.cloudflare_enabled, input.http_port)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct DnsAlias {
    alias: Option<String>,
}

pub(super) async fn set_dns_alias(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<DnsAlias>,
) -> Result<StatusCode, ApiError> {
    if app.config.dns.is_none() {
        return Err((StatusCode::CONFLICT, "Private DNS is not configured."));
    }
    let alias = input
        .alias
        .map(|alias| alias.trim().to_owned())
        .filter(|alias| !alias.is_empty());
    if alias
        .as_ref()
        .is_some_and(|label| label.contains('.') || !vmotter_edge::valid_hostname(label))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a single lowercase DNS label.",
        ));
    }
    if private_balancer_suffix(&app.config).is_some()
        && alias.as_deref().is_some_and(|name| name.starts_with("lb-"))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "The lb- prefix is reserved for private load balancers.",
        ));
    }
    let changed = task::spawn_blocking(move || jobs::set_dns_alias(id, jobs::DEFAULT_PROJECT, alias))
        .await
        .map_err(internal)?
        .map_err(|error| unique_conflict(error, "This DNS name is already assigned."))?;
    if changed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "No private NIC was found for that VM.",
        ))
    }
}
