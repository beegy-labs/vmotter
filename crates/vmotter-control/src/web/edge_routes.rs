use super::*;
use std::collections::BTreeSet;

fn require_edge_token(app: &App, headers: &HeaderMap) -> Result<(), ApiError> {
    let valid = app
        .edge_token
        .as_ref()
        .is_some_and(|token| auth::matches_bearer(headers, token));
    if !valid {
        return Err((StatusCode::UNAUTHORIZED, "Invalid edge credential."));
    }
    Ok(())
}

pub(super) async fn edge_state(
    State(app): State<App>,
) -> Result<([(&'static str, &'static str); 1], Json<Value>), ApiError> {
    let mut value = task::spawn_blocking(edge::state)
        .await
        .map_err(internal)?
        .map_err(internal)?;
    value["ssh_ports"] = serde_json::json!(app.config.ssh_ports);
    value["ssh_ingress"] = serde_json::json!(app.config.ssh_ingress);
    value["kubernetes_edge"] = serde_json::json!(app.config.kubernetes_edge);
    Ok(([("cache-control", "no-store")], Json(value)))
}

pub(super) const GATEWAY_HOSTNAME_CONFLICT: ApiError = (
    StatusCode::CONFLICT,
    "This hostname is reserved for a VKS Gateway.",
);

pub(super) fn gateway_hostname(config: &Config, hostname: &str) -> bool {
    config.project_gateway.as_ref()
        .is_some_and(|gateway| gateway.hostnames().any(|reserved| reserved == hostname))
        || config.managed_vks_executor.as_ref()
            .and_then(|settings| settings.web_suffix.as_deref())
            .and_then(|suffix| hostname.strip_suffix(&format!(".{suffix}")))
            .and_then(|label| label.strip_prefix("vks-"))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub(super) async fn save_edge_policy(
    State(app): State<App>,
    Json(policy): Json<edge::Desired>,
) -> Result<StatusCode, ApiError> {
    policy
        .validate()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid or duplicate edge route."))?;
    let gateway_names = app.config.project_gateway.iter()
        .flat_map(|gateway| gateway.hostnames()).map(str::to_owned).collect();
    task::spawn_blocking(move || edge::save(policy, &gateway_names))
        .await
        .map_err(internal)?
        .map_err(|error| {
            if error.is::<edge::GatewayHostnameConflict>() {
                GATEWAY_HOSTNAME_CONFLICT
            } else {
                internal(error)
            }
        })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoadBalancerRequest {
    targets: Vec<edge::BalancerTarget>,
    #[serde(default)]
    replace_unavailable_targets: bool,
    #[serde(default = "edge::enabled")]
    public: bool,
}

fn load_balancer_hostname(config: &Config, name: &str) -> Result<String, ApiError> {
    let zone = config
        .cloudflare_zone
        .as_deref()
        .or_else(|| private_balancer_suffix(config))
        .ok_or((
            StatusCode::CONFLICT,
            "Configure a load balancer domain in the infrastructure dashboard.",
        ))?;
    let hostname = format!("lb-{name}.{zone}");
    if name.len() > 41 || name.contains('.') || !vmotter_edge::valid_hostname(name) {
        return Err((StatusCode::BAD_REQUEST, "Enter a valid load balancer name."));
    }
    Ok(hostname)
}

pub(super) async fn load_balancer_options(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    task::spawn_blocking(move || -> Result<_> {
        let (_, port) = crate::networking::settings::domain_settings()?;
        Ok(Json(serde_json::json!({
            "cloudflare_zone": app.config.cloudflare_zone,
            "private_load_balancers": private_balancer_suffix(&app.config).is_some(),
            "http_port": port,
        })))
    }).await.map_err(internal)?.map_err(internal)
}

pub(super) async fn load_balancer_traffic(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Option<vmotter_edge::Traffic>>, ApiError> {
    let config = app.config;
    task::spawn_blocking(move || edge::load_balancer_traffic(&project, private_balancer_suffix(&config)))
        .await.map_err(internal)?.map(Json).map_err(internal)
}

pub(super) fn balancer_subnets(config: &Config) -> Vec<Uuid> {
    config.managed_subnets.iter()
        .filter_map(|(id, settings)| (settings.overlay_interface.is_some() && config.edge_dhcp_subnets.contains(id)).then_some(*id))
        .collect()
}

pub(super) async fn list_load_balancers(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Vec<edge::LoadBalancerView>>, ApiError> {
    let config = app.config;
    task::spawn_blocking(move || edge::list_load_balancers(&project, &balancer_subnets(&config), private_balancer_suffix(&config)))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

pub(super) async fn save_load_balancer(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Path(name): Path<String>,
    Json(input): Json<LoadBalancerRequest>,
) -> Result<StatusCode, ApiError> {
    write_load_balancer(&app, project, &name, input, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn create_load_balancer(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(input): Json<LoadBalancerRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (name, _) = crate::dns::new_labels();
    let hostname = write_load_balancer(&app, project, &name, input, true).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "hostname": hostname })),
    ))
}

async fn write_load_balancer(
    app: &App,
    project: String,
    name: &str,
    input: LoadBalancerRequest,
    create: bool,
) -> Result<String, ApiError> {
    let hostname = load_balancer_hostname(&app.config, name)?;
    let stored_hostname = hostname.clone();
    let private_suffix = private_balancer_suffix(&app.config);
    if gateway_hostname(&app.config, &hostname)
        || private_suffix.is_some_and(|suffix| {
            gateway_hostname(&app.config, &edge::private_load_balancer_name(&hostname, suffix))
        })
    {
        return Err(GATEWAY_HOSTNAME_CONFLICT);
    }
    let private_enabled = private_suffix.is_some();
    if (input.public && app.config.cloudflare_zone.is_none()) || (!input.public && !private_enabled)
    {
        return Err((
            StatusCode::CONFLICT,
            "The selected load balancer network is unavailable.",
        ));
    }
    if input.targets.is_empty() || !edge::valid_balancer_targets(&input.targets) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose 1 to 16 different VMs and enter a valid port for each.",
        ));
    }
    let subnets = balancer_subnets(&app.config);
    task::spawn_blocking(move || {
        edge::save_load_balancer(
            &project,
            &subnets,
            stored_hostname,
            input.targets,
            create,
            input.public,
            private_enabled,
            input.replace_unavailable_targets,
        )
    })
    .await
    .map_err(internal)?
    .map_err(|error| {
        eprintln!("VMOtter load balancer: {error:#}");
        (
            StatusCode::CONFLICT,
            "Could not save the load balancer. Check its target VMs.",
        )
    })?;
    Ok(hostname)
}

pub(super) async fn delete_load_balancer(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let hostname = load_balancer_hostname(&app.config, &name)?;
    task::spawn_blocking(move || edge::delete_load_balancer(&hostname, &project))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

type GatewayRoutes = (
    Vec<vmotter_edge::HttpLoadBalancer>,
    std::collections::BTreeMap<std::net::SocketAddrV4, Uuid>,
);

// Missing observations must not acknowledge a withdrawal or release a port.
fn gateway_sources(
    shared: Result<GatewayRoutes>,
    managed: Result<GatewayRoutes>,
    reserved: impl Fn(&str) -> bool,
) -> (Vec<vmotter_edge::HttpLoadBalancer>, std::collections::BTreeMap<std::net::SocketAddrV4, Uuid>, bool) {
    let complete = shared.is_ok() && managed.is_ok();
    let (mut routes, mut approvals) = shared.unwrap_or_else(|error| {
        eprintln!("VMOtter project Gateway: {error:#}");
        Default::default()
    });
    match managed {
        Ok((web, targets)) => {
            for route in web {
                if !reserved(&route.hostname) {
                    for socket in &route.targets {
                        if let Some(subnet) = targets.get(socket) {
                            approvals.insert(*socket, *subnet);
                        }
                    }
                    routes.push(route);
                }
            }
        }
        Err(error) => eprintln!("VMOtter managed VKS Edge routes: {error:#}"),
    }
    (routes, approvals, complete)
}

#[test]
fn shared_failure_preserves_independent_web_without_confirming_drains() {
    let socket = "192.0.2.1:31000".parse().unwrap();
    let subnet = Uuid::new_v4();
    let web = || vmotter_edge::HttpLoadBalancer {
        hostname: "managed.example.test".into(), targets: vec![socket], resource_id: None,
        public: true, private_hostname: None, validity: Some(vmotter_edge::RouteValidity { from: 1, until: 45 }),
    };
    let managed = || Ok((vec![web()], [(socket, subnet)].into()));
    let failed = || Err(anyhow::anyhow!("inventory unavailable"));
    let (routes, targets, complete) = gateway_sources(failed(), managed(), |_| false);
    assert!(!complete);
    assert_eq!(routes.len(), 1);
    assert_eq!(targets.get(&socket), Some(&subnet));
    let (routes, targets, complete) = gateway_sources(failed(), managed(), |_| true);
    assert!(!complete && routes.is_empty() && targets.is_empty());
    assert!(!gateway_sources(Ok(Default::default()), failed(), |_| false).2);
    assert!(gateway_sources(Ok(Default::default()), managed(), |_| false).2);
}

pub(super) async fn edge_policy(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<
    (
        [(&'static str, &'static str); 1],
        Json<vmotter_edge::Snapshot>,
    ),
    ApiError,
> {
    require_edge_token(&app, &headers)?;
    let archive = headers
        .get("x-vmotter-traffic-windows")
        .is_some_and(|value| value == "1")
        && (app.observation_master.is_some()
            || app.config.instance_history.as_ref().is_some_and(|settings| settings.load_balancers));
    let supports_gateway = headers
        .get("x-vmotter-gateway-validity")
        .is_some_and(|value| value == "1");
    let direct_https = headers.get("x-vmotter-direct-https").is_some_and(|value| value == "1");
    let supports_gateway_drain = headers.get("x-vmotter-gateway-drain").is_some_and(|value| value == "1");
    let supports_route_evidence = headers
        .get("x-vmotter-route-evidence")
        .is_some_and(|value| value == "1");
    let supports_managed_egress = headers.get("x-vmotter-managed-egress")
        .is_some_and(|value| value == "1");
    let supports_managed_dhcp = headers
        .get("x-vmotter-managed-dhcp")
        .is_some_and(|value| value == "1");
    let supports_withdrawals = headers.get("x-vmotter-withdrawals").is_some_and(|value| value == "1");
    let supports_managed_subnets = headers.get("x-vmotter-managed-subnets").is_some_and(|value| value == "1");
    let ssh_tls_port = headers
        .get("x-vmotter-ssh-tls-port")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u16>().ok());
    let observed_at = crate::clock::epoch_seconds().map_err(internal)?;
    let config = Arc::clone(&app.config);
    let (route_configuration, leases) = task::spawn_blocking(move || -> Result<_> {
        let route_configuration = edge::route_configuration(supports_route_evidence, archive)?;
        let leases = config
            .dns
            .as_ref()
            .map(DnsConfig::active_leases)
            .transpose()?
            .unwrap_or_default();
        Ok((route_configuration, leases))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let generation = route_configuration.generation;
    let desired = &route_configuration.desired;
    let addresses = leases
        .iter()
        .map(|(id, lease)| (*id, lease.address))
        .collect();
    let mut policy = desired.resolve(&addresses, private_balancer_suffix(&app.config));
    if supports_managed_dhcp && !app.config.edge_dhcp_subnets.is_empty() {
        let config = Arc::clone(&app.config);
        policy.managed_dhcp = task::spawn_blocking(move || {
            edge::dhcp_reservations(&config.edge_dhcp_subnets, &config.reserved_networks)
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;
    }
    let managed = if supports_gateway && supports_managed_subnets && supports_managed_dhcp {
        let subnets = balancer_subnets(&app.config);
        let managed = task::spawn_blocking(move || crate::networking::managed_balancers::active(&subnets))
            .await.map_err(internal)?.map_err(internal)?;
        desired.resolve_managed_balancers(&mut policy, &managed, observed_at);
        managed
    } else {
        Default::default()
    };
    if supports_managed_egress && !policy.managed_dhcp.is_empty() {
        policy.egress_exclusions = app.config.reserved_networks.iter().cloned().collect();
    }
    let mut route_targets: Vec<_> = if supports_route_evidence {
        let offered: std::collections::HashMap<_, _> = policy.load_balancers.iter()
            .filter(|pool| pool.validity.is_some())
            .map(|pool| (pool.hostname.as_str(), &pool.targets)).collect();
        desired.public_target_bindings()
            .filter_map(|(route, project)| {
                let address = if let Some(project) = project {
                    let (owner, lease) = managed.get(&route.vm)?;
                    let socket = std::net::SocketAddrV4::new(lease.address, route.port);
                    let sockets = offered.get(route.listener.as_str())?;
                    (owner == project && sockets.contains(&socket)).then_some(lease.address)?
                } else {
                    *addresses.get(&route.vm)?
                };
                Some(crate::route_evidence::ResolvedTarget { route, address })
            })
            .collect()
    } else {
        Vec::new()
    };
    if archive {
        for pool in &mut policy.load_balancers {
            pool.resource_id = route_configuration.identities.get(&pool.hostname).copied();
        }
    }
    let supports_aliases = headers.get("x-vmotter-web-aliases").is_some_and(|value| value == "1");
    let alias_addresses: BTreeSet<std::net::IpAddr> = headers.get("x-vmotter-web-alias-addresses")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').map(str::parse).collect::<std::result::Result<_,_>>().ok())
        .unwrap_or_default();

    let mut gateway_offer = None;
    if supports_gateway {
        let shared = project_gateway::routes(&app, &leases, observed_at, supports_managed_subnets).await;
        // Read managed evidence even when the shared worker inventory failed.
        // Read it last so its lease deadlines are fresh at publication.
        let managed_web = if direct_https && supports_managed_subnets
            && let Some(settings) = app.config.managed_vks_executor.clone()
            && settings.web_suffix.is_some()
        {
            task::spawn_blocking(move || super::vks_web::routes(&settings, observed_at))
                .await.unwrap_or_else(|error| Err(error.into()))
        } else {
            Ok(Default::default())
        };
        let (routes, approvals, complete) = gateway_sources(shared, managed_web, |name| {
            app.config.project_gateway.as_ref().is_some_and(|g| g.hostnames().any(|host| host == name))
        });
        let manual_count = policy.load_balancers.len();
        desired.merge_gateway_routes(&mut policy, routes);
        policy.target_subnets.extend(approvals.into_iter().filter(|(socket, _)| {
            policy.load_balancers[manual_count..].iter().any(|pool| pool.targets.contains(socket))
        }));
        if supports_aliases && direct_https && supports_managed_subnets && supports_managed_dhcp
            && let Some(settings) = app.config.managed_vks_executor.as_ref()
            && !alias_addresses.is_empty()
            && alias_addresses == settings.web_alias_edge_addresses
        {
            let subnets: BTreeSet<_> = settings.worker_subnets.iter().copied()
                .filter(|id| policy.managed_dhcp.contains_key(id)).collect();
            let limit = vmotter_edge::MAX_ROUTES.saturating_sub(
                policy.http.len()+policy.tcp.len()+policy.load_balancers.len());
            let reserved: BTreeSet<_> = policy.http.iter().map(|route| route.hostname.clone())
                .chain(policy.load_balancers.iter().map(|pool| pool.hostname.clone())).collect();
            match task::spawn_blocking(move || super::vks_web_dns::routes(&subnets, observed_at, limit)).await {
                Ok(Ok(aliases)) => for (route, subnet) in aliases {
                    if !reserved.contains(&route.hostname) && !gateway_hostname(&app.config, &route.hostname) {
                        policy.target_subnets.insert(route.target, subnet);
                        policy.web_aliases.push(route);
                    }
                },
                Ok(Err(error)) => eprintln!("VMOtter VKS web alias routes: {error:#}"),
                Err(error) => eprintln!("VMOtter VKS web alias route task: {error}"),
            }
        }
        if complete && (app.config.project_gateway.is_some()
            || app.config.managed_vks_executor.as_ref().is_some_and(|s| !s.worker_subnets.is_empty()))
        {
            let (offer, offered_policy) = task::spawn_blocking(move || {
                if supports_gateway_drain && supports_managed_dhcp && supports_managed_subnets {
                    let live: std::collections::BTreeSet<_> = policy.targets().map(|target| *target.ip()).collect();
                    policy.gateway_drains = crate::gateway_publication::drains(generation)?
                        .into_iter()
                        .filter(|entry| !live.contains(&entry.address) && policy.managed_dhcp.get(&entry.subnet)
                            .is_some_and(|plan| plan.reservations.iter().any(|lease| lease.address == entry.address)))
                        .collect();
                }
                let ports: Vec<_> = policy.gateway_drains.iter().map(|entry| entry.port).collect();
                let offer = crate::gateway_publication::offer(
                    generation,
                    observed_at,
                    &policy.load_balancers[manual_count..],
                    &ports,
                    direct_https,
                )?;
                Ok::<_, anyhow::Error>((offer, policy))
            })
            .await
            .map_err(internal)?
            .map_err(internal)?;
            gateway_offer = Some(offer);
            policy = offered_policy;
        }
    }
    let mut ssh_targets = Vec::new();
    let version_addendum = headers.get("x-vmotter-ssh-versionaddendum").is_some_and(|v| v == "1");
    let matching_listener = if version_addendum {
        app.config.ssh_version_addendum && ssh_tls_port.is_none()
    } else {
        ssh_tls_port.is_some() && ssh_tls_port == app.config.ssh_tls_port
    };
    if matching_listener {
        let limit = vmotter_edge::MAX_ROUTES
            .saturating_sub(policy.http.len() + policy.tcp.len() + policy.load_balancers.len() + policy.web_aliases.len());
        match task::spawn_blocking(move || super::public_ssh::routes(&leases, observed_at)).await {
            Ok(Ok(routes)) => {
                for (vm, route) in routes.into_iter().take(limit) {
                    ssh_targets.push(crate::route_evidence::ResolvedTarget {
                        route: super::public_ssh::route_target(vm, &route.hostname, version_addendum),
                        address: *route.target.ip(),
                    });
                    policy.ssh_tls.push(route);
                }
            }
            failure => eprintln!("VMOtter SSH TLS routes are unavailable: {failure:?}"),
        }
        let zone = app.config.cloudflare_zone.clone();
        match task::spawn_blocking(move || super::public_ssh::managed_routes(&managed, observed_at, zone.as_deref())).await {
            Ok(Ok(routes)) => {
                for (vm, route, subnet) in routes.into_iter().take(limit.saturating_sub(policy.ssh_tls.len())) {
                    ssh_targets.push(crate::route_evidence::ResolvedTarget {
                        route: super::public_ssh::route_target(vm, &route.hostname, version_addendum),
                        address: *route.target.ip(),
                    });
                    policy.target_subnets.insert(route.target, subnet);
                    policy.ssh_tls.push(route);
                }
            }
            failure => eprintln!("VMOtter managed SSH TLS routes are unavailable: {failure:?}"),
        }
    }
    if let Some(suffix) = app.config.managed_vks_executor.as_ref().and_then(|s| s.api_suffix.as_ref())
        .filter(|suffix| headers.get("x-vmotter-kubernetes-tls").and_then(|value| value.to_str().ok()) == Some(suffix.as_str()))
        .filter(|_| headers.get("x-vmotter-kubernetes-port").and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u16>().ok()) == Some(vmotter_edge::KUBERNETES_API_PORT))
    {
        let upstreams = headers.get("x-vmotter-kubernetes-upstreams").and_then(|value| value.to_str().ok())
            .map(|value| value.split(',').filter_map(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
                .filter(std::net::Ipv4Addr::is_private).take(vmotter_edge::MAX_ROUTES)
                .map(|ip| ip.to_string()).collect::<Vec<_>>()).unwrap_or_default();
        let remaining = vmotter_edge::MAX_ROUTES.saturating_sub(
            policy.http.len()+policy.tcp.len()+policy.load_balancers.len()+policy.ssh_tls.len()+policy.web_aliases.len());
        if remaining>0 && !upstreams.is_empty() {
            let route_suffix = suffix.clone();
            let route_upstreams = upstreams.clone();
            policy.kubernetes_tls = task::spawn_blocking(move || {
                managed_api_routes(&route_suffix,&route_upstreams,observed_at,remaining as i64)
            }).await.map_err(internal)?.map_err(internal)?;
        }
        if !upstreams.is_empty()
            && headers.get("x-vmotter-kubernetes-drain").is_some_and(|value| value == "1")
        {
            let suffix = suffix.clone();
            let live: std::collections::BTreeSet<_> = policy.targets().collect();
            policy.kubernetes_drains = task::spawn_blocking(move || {
                managed_api_drains(&suffix, &upstreams, &live)
            }).await.map_err(internal)?.map_err(internal)?;
        }
    }
    if supports_managed_dhcp && supports_withdrawals && !policy.managed_dhcp.is_empty() {
        let subnets = app.config.edge_dhcp_subnets.clone();
        let withdrawn = task::spawn_blocking(move || edge::withdrawals(&subnets))
            .await
            .map_err(internal)?
            .map_err(internal)?;
        let live: std::collections::BTreeSet<_> =
            policy.targets().map(|target| *target.ip()).collect();
        policy.withdrawals = withdrawn
            .into_iter()
            .filter(|entry| {
                !live.contains(&entry.address)
                    && policy.managed_dhcp.get(&entry.subnet).is_some_and(|plan| {
                        plan.reservations
                            .iter()
                            .all(|reservation| reservation.address != entry.address)
                    })
            })
            .collect();
    }
    let route_offer = if supports_route_evidence {
        route_targets.extend(ssh_targets);
        let offer = task::spawn_blocking(move || crate::route_evidence::offer(generation, &route_targets))
            .await
            .map_err(internal)?
            .map_err(internal)?
            .ok_or((StatusCode::SERVICE_UNAVAILABLE, "Edge policy changed while preparing the snapshot."))?;
        Some(offer)
    } else {
        None
    };
    let policy = vmotter_edge::Snapshot {
        generation,
        policy,
        gateway_offer,
        route_offer,
    };
    Ok(([("cache-control", "no-store")], Json(policy)))
}

pub(super) async fn edge_report(
    State(app): State<App>,
    headers: HeaderMap,
    Json(status): Json<vmotter_edge::Status>,
) -> Result<StatusCode, ApiError> {
    require_edge_token(&app, &headers)?;
    let generation = status.generation;
    let route_offer = status.route_offer;
    let applied = status.applied;
    let api_drains = status.drained_kubernetes.clone();
    let monitor = app.observation_master.is_some();
    let archive = app.observation_master.is_some()
        || app.config.instance_history.as_ref().is_some_and(|settings| settings.load_balancers);
    let suffix = private_balancer_suffix(&app.config).map(str::to_owned);
    let subnets = app.config.edge_dhcp_subnets.clone();
    let accepted = task::spawn_blocking(move || {
        let accepted = edge::report(status, archive, monitor, suffix.as_deref(), &subnets)?;
        if accepted && let Some(offer) = route_offer {
            let outcome = crate::storage::connect().and_then(|mut db| {
                crate::route_evidence::acknowledge(&mut db, offer, generation, applied)
            });
            if let Err(error) = outcome {
                eprintln!("VMOtter could not record the Edge route report: {error:#}");
            }
        }
        if accepted && applied && !api_drains.is_empty() {
            record_managed_api_drains(generation, &api_drains)?;
        }
        Ok::<_, anyhow::Error>(accepted)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if accepted {
        super::installation::record_edge(&app, generation).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

type ApiDrains = std::collections::BTreeMap<Uuid, std::net::SocketAddrV4>;

fn managed_api_drains(
    suffix: &str,
    upstreams: &[String],
    live: &std::collections::BTreeSet<std::net::SocketAddrV4>,
) -> Result<ApiDrains> {
    let rows = crate::storage::connect()?.query(
        "SELECT operation_id,host(management_address) FROM vmotter.vks_api_drain_targets
         WHERE split_part(api_hostname,'.',1) LIKE 'vks-%'
           AND right(api_hostname,length($1::text)+1)='.'||$1::text
           AND host(management_address)=ANY($2)
         ORDER BY created_at,operation_id LIMIT $3",
        &[&suffix, &upstreams, &(vmotter_edge::MAX_ROUTES as i64)],
    )?;
    let mut drains = ApiDrains::new();
    for row in rows {
        let address = row.get::<_, String>(1).parse()?;
        let socket = std::net::SocketAddrV4::new(address, 6443);
        if !live.contains(&socket) {
            drains.insert(row.get(0), socket);
        }
    }
    Ok(drains)
}

pub(super) fn record_managed_api_drains(generation: i64, drains: &ApiDrains) -> Result<()> {
    let entries: Vec<_> = drains.iter().filter(|(_, target)| target.port() == 6443)
        .map(|(op, target)| serde_json::json!({"operation": op, "address": target.ip()}))
        .collect();
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    if tx.query_one("SELECT generation FROM vmotter.edge_policy WHERE id FOR UPDATE", &[])?
        .get::<_, i64>(0) == generation
    {
        tx.execute(
            "UPDATE vmotter.vks_cluster_operations op
             SET api_drained_at=clock_timestamp(),api_drain_edge_generation=$1
             FROM vmotter.vks_api_drain_targets t
             JOIN jsonb_to_recordset($2::jsonb) AS ack(operation uuid,address inet)
               ON ack.operation=t.operation_id AND ack.address=t.management_address
             WHERE op.id=t.operation_id",
            &[&generation, &serde_json::json!(entries)],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn managed_api_routes(
    suffix: &str, upstreams: &[String], time: u64, limit: i64,
) -> Result<Vec<vmotter_edge::KubernetesTlsRoute>> {
    let rows = crate::storage::connect()?.query(
        "SELECT c.api_hostname,host(h.management_address)
         FROM vmotter.vks_clusters c
         JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
         JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.state='eligible'
         JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
             AND op.execution_host_revision=h.revision AND op.state='succeeded'
         WHERE c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'
           AND c.api_tls_generation=c.generation AND c.control_plane_ca_fingerprint IS NOT NULL
           AND c.api_hostname=concat('vks-',replace(c.id::text,'-',''),'.',$1::text)
           AND host(h.management_address)=ANY($2)
         ORDER BY c.id LIMIT $3", &[&suffix,&upstreams,&limit],
    )?;
    rows.into_iter().map(|row| Ok(vmotter_edge::KubernetesTlsRoute {
        hostname: row.get(0),
        target: std::net::SocketAddrV4::new(row.get::<_,String>(1).parse()?,6443),
        validity: vmotter_edge::RouteValidity {
            from: time.saturating_sub(2),
            until: time.saturating_add(60),
        },
    })).collect()
}
