use super::*;
use crate::dns::ActiveLease;
use std::{
    collections::{BTreeSet, HashMap},
    net::SocketAddrV4,
};
use vmotter_edge::{HttpLoadBalancer, RouteValidity};

const GATEWAY_NAMESPACE: &str = "vmotter-gateway";
const GATEWAY_NAME: &str = "project-default";
const GATEWAY_CLASS: &str = "vmotter-private-nodeport";
const LISTENER: &str = "web";
const CILIUM: &str = "io.cilium/gateway-controller";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    reader_kubeconfig: PathBuf,
    hostnames: BTreeSet<String>,
    pub(super) tunnel_id: Option<Uuid>,
}

impl Settings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            !self.tunnel_id.is_some_and(|id| id.is_nil()),
            "use a real Gateway tunnel ID"
        );
        ensure!(
            self.reader_kubeconfig.is_absolute(),
            "use an absolute Gateway reader kubeconfig path"
        );
        ensure!(
            !self.hostnames.is_empty()
                && self.hostnames.len() <= 32
                && self
                    .hostnames
                    .iter()
                    .all(|host| vmotter_edge::valid_hostname(host) && host.contains('.')),
            "configure 1 to 32 exact project Gateway hostnames"
        );
        Ok(())
    }

    pub(super) async fn get(&self, kubectl: &FilePath, args: &[&str]) -> Result<Value> {
        let output = timeout(
            Duration::from_secs(6),
            project_kubectl(kubectl, &self.reader_kubeconfig, 5)
                .args(["get", "-o", "json"])
                .args(args)
                .output(),
        )
        .await
        .context("Gateway read timed out")??;
        ensure!(
            output.status.success(),
            "Gateway resources could not be read"
        );
        serde_json::from_slice(&output.stdout).context("decode Gateway resources")
    }
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn current_condition(conditions: &Value, name: &str, generation: &Value) -> bool {
    generation.is_u64()
        && items(conditions).any(|condition| {
            condition["type"] == name
                && condition["status"] == "True"
                && condition["observedGeneration"] == *generation
        })
}

fn node_port(gateway: &Value, service: &Value) -> Option<u16> {
    let uid = gateway["metadata"]["uid"].as_str()?;
    let generation = &gateway["metadata"]["generation"];
    let listener = items(&gateway["spec"]["listeners"]).find(|item| item["name"] == LISTENER)?;
    let listener_status =
        items(&gateway["status"]["listeners"]).find(|item| item["name"] == LISTENER)?;
    if gateway["metadata"]["name"] != GATEWAY_NAME
        || gateway["metadata"]["namespace"] != GATEWAY_NAMESPACE
        || gateway["spec"]["gatewayClassName"] != GATEWAY_CLASS
        || listener["protocol"] != "HTTP"
        || listener["port"] != 80
        || !gateway["metadata"]["deletionTimestamp"].is_null()
        || !service["metadata"]["deletionTimestamp"].is_null()
        || !current_condition(&gateway["status"]["conditions"], "Accepted", generation)
        || !current_condition(&listener_status["conditions"], "Accepted", generation)
        || !current_condition(&listener_status["conditions"], "ResolvedRefs", generation)
        || service["spec"]["type"] != "NodePort"
        || !items(&service["metadata"]["ownerReferences"]).any(|owner| {
            owner["apiVersion"] == "gateway.networking.k8s.io/v1"
                && owner["kind"] == "Gateway"
                && owner["name"] == GATEWAY_NAME
                && owner["uid"] == uid
                && owner["controller"] == true
        })
    {
        return None;
    }
    let port = items(&service["spec"]["ports"])
        .find(|port| port["port"] == 80 && port["protocol"] == "TCP")?;
    let value = u16::try_from(port["nodePort"].as_u64()?).ok()?;
    (30000..=32767).contains(&value).then_some(value)
}

fn parent_matches(parent: &Value) -> bool {
    parent["name"] == GATEWAY_NAME
        && parent["namespace"] == GATEWAY_NAMESPACE
        && parent["sectionName"] == LISTENER
        && parent["group"] == "gateway.networking.k8s.io"
        && parent["kind"] == "Gateway"
}

fn accepted_routes<'a>(
    routes: &'a Value,
    allowed: &'a BTreeSet<String>,
) -> BTreeMap<&'a str, &'a Value> {
    allowed
        .iter()
        .filter_map(|host| match route_state(routes, host) {
            (Some(route), RouteState::Accepted) => Some((host.as_str(), route)),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Candidate {
    until: u64,
    managed: Option<(Uuid, Uuid)>,
}

fn targets(
    nodes: &Value,
    jobs: &[Job],
    leases: &HashMap<Uuid, ActiveLease>,
    managed: &HashMap<Uuid, edge::ManagedLease>,
    pool: &str,
    port: u16,
) -> BTreeMap<SocketAddrV4, Candidate> {
    let mut addresses = BTreeMap::new();
    for job in jobs {
        let Some(group) = job.worker_group_id.as_deref() else { continue; };
        if job.project_id != "default"
            || (job.network_port_id.is_none() && group != "default")
            || job.deletion_state.is_some()
            || !job.worker_node_ready
        {
            continue;
        }
        let (Some(vm), Some(uid)) = (instance_uuid(job), job.worker_node_uid.as_deref()) else {
            continue;
        };
        let vm_label = vm.to_string();
        let lease = managed.get(&vm);
        let expected_subnet = lease.map(|lease| lease.subnet.to_string());
        let placement = lease.map(|lease| worker_cluster::Placement {
            project: &job.project_id, group, vpc: lease.vpc, subnet: lease.subnet,
        });
        let live = items(&nodes["items"]).any(|node| {
            let labels = &node["metadata"]["labels"];
            node["metadata"]["name"] == job.name
                && node["metadata"]["uid"] == uid
                && node["metadata"]["deletionTimestamp"].is_null()
                && labels["vmotter.io/worker"] == vm_label
                && labels["vmotter.io/worker-group"] == group
                && placement.as_ref().is_none_or(|placement| placement.matches(labels))
                && match expected_subnet.as_deref() {
                    Some(subnet) => labels[worker_cluster::DATA_SUBNET_LABEL].as_str() == Some(subnet),
                    None => job.network_port_id.is_none() && labels.get(worker_cluster::DATA_SUBNET_LABEL).is_none(),
                }
                && labels["apps.openyurt.io/nodepool"] == pool
                && labels
                    .get("node-role.kubernetes.io/control-plane")
                    .is_none()
                && labels.get("node-role.kubernetes.io/master").is_none()
                && items(&node["status"]["conditions"])
                    .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
        });
        if !live { continue; }
        if let Some(lease) = lease {
            addresses.insert(SocketAddrV4::new(lease.address, port), Candidate {
                until: lease.expires_at,
                managed: Some((lease.vpc, lease.subnet)),
            });
        } else if let Some(lease) = leases.get(&vm) {
            addresses.insert(SocketAddrV4::new(lease.address, port), Candidate {
                until: lease.expires_at,
                managed: None,
            });
        }
    }
    let vpcs: BTreeSet<_> = addresses.values().filter_map(|candidate| candidate.managed.map(|(vpc, _)| vpc)).collect();
    if vpcs.len() == 1 {
        addresses.retain(|_, candidate| candidate.managed.is_some());
    } else {
        // Until the cluster has tenant-specific Gateways, never combine their backends.
        addresses.retain(|_, candidate| candidate.managed.is_none());
    }
    addresses
}

async fn gateway_entry_point(config: &Settings, kubectl: &FilePath) -> Result<(Value, Value)> {
    let gateway = config.get(kubectl, &["-n", GATEWAY_NAMESPACE, "gateway", GATEWAY_NAME]);
    let service = config.get(
        kubectl,
        &["-n", GATEWAY_NAMESPACE, "service", "cilium-gateway-project-default"],
    );
    tokio::try_join!(gateway, service)
}

async fn gateway_resources(app: &App, config: &Settings) -> Result<(Value, Value, Value, Value)> {
    let kubectl = app.config.worker_cluster.as_ref()
        .context("project Gateway cluster is unavailable")?.kubectl_path();
    let entry_point = gateway_entry_point(config, kubectl);
    let routes = config.get(kubectl, &["-n", PROJECT_NAMESPACE, "httproutes"]);
    let nodes = config.get(kubectl, &["nodes", "-l", "vmotter.io/worker"]);
    let ((gateway, service), routes, nodes) = tokio::try_join!(entry_point, routes, nodes)?;
    Ok((gateway, service, routes, nodes))
}

pub(super) async fn verified_node_port(app: &App, subnet: Uuid) -> Result<u16> {
    let config = app
        .config
        .project_gateway
        .as_ref()
        .context("project Gateway is not configured")?;
    let kubectl = app.config.worker_cluster.as_ref()
        .context("project Gateway cluster is unavailable")?.kubectl_path();
    let ((gateway, service), ()) = tokio::try_join!(
        gateway_entry_point(config, kubectl),
        super::vks_network::verify(app, subnet),
    )?;
    node_port(&gateway, &service).context("the Gateway-owned NodePort is not ready")
}

async fn verified_managed_leases(
    app: &App,
    mut leases: HashMap<Uuid, edge::ManagedLease>,
) -> HashMap<Uuid, edge::ManagedLease> {
    let candidates: BTreeSet<_> = leases.values().map(|lease| lease.subnet).collect();
    for subnet in candidates {
        if let Err(error) = super::vks_network::verify(app, subnet).await {
            eprintln!("VMOtter VKS data subnet {subnet}: {error:#}");
            leases.retain(|_, lease| lease.subnet != subnet);
        }
    }
    leases
}

pub(super) async fn routes(
    app: &App,
    leases: &HashMap<Uuid, ActiveLease>,
    observed_at: u64,
    supports_managed: bool,
) -> Result<(Vec<HttpLoadBalancer>, BTreeMap<SocketAddrV4, Uuid>)> {
    let Some(config) = &app.config.project_gateway else {
        return Ok((Vec::new(), BTreeMap::new()));
    };
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .context("project Gateway cluster is unavailable")?;
    let (resources, backends) = tokio::join!(
        gateway_resources(app, config),
        backend_resources(config, cluster.kubectl_path()),
    );
    let (gateway, service, routes, nodes) = resources?;
    let port = node_port(&gateway, &service).context("Gateway NodePort is not ready")?;
    let subnets = app.config.edge_dhcp_subnets.clone();
    let (jobs, managed) = task::spawn_blocking(move || -> Result<_> {
        let managed = if supports_managed { edge::observed_vks_leases(&subnets)? } else { HashMap::new() };
        Ok((worker_group::provisioned()?, managed))
    }).await??;
    let managed = verified_managed_leases(app, managed).await;
    let boundary = observed_at / 5 * 5;
    let from = boundary.saturating_sub(5);
    let now = crate::clock::epoch_seconds()?;
    let candidates: Vec<_> = targets(&nodes, &jobs, leases, &managed, &cluster.node_pool, port)
        .into_iter()
        .filter(|(_, candidate)| candidate.until > now)
        .take(vmotter_edge::MAX_BALANCER_TARGETS)
        .collect();
    let until = candidates
        .iter()
        .map(|(_, candidate)| candidate.until)
        .fold(boundary.saturating_add(60), u64::min);
    let targets: Vec<_> = if until > now {
        candidates.iter().map(|(address, _)| *address).collect()
    } else {
        Vec::new()
    };
    let routes: Vec<_> = accepted_routes(&routes, &config.hostnames)
        .into_iter()
        .map(|(hostname, route)| {
            let targets = targets_for_route(route, backends.as_ref().ok(), &targets).to_vec();
            HttpLoadBalancer {
                validity: (!targets.is_empty()).then_some(RouteValidity { from, until }),
                resource_id: None,
                hostname: hostname.to_owned(),
                targets,
                public: true,
                private_hostname: None,
            }
        })
        .collect();
    let approvals = candidates.into_iter().filter_map(|(socket, candidate)| {
        let (_, subnet) = candidate.managed?;
        routes.iter().any(|route| route.targets.contains(&socket)).then_some((socket, subnet))
    }).collect();
    Ok((routes, approvals))
}

#[derive(Serialize)]
pub(super) struct Connectivity {
    observed_at: u64,
    hosts: Vec<HostStatus>,
}

#[derive(Serialize)]
struct HostStatus {
    hostname: String,
    route: Option<String>,
    route_state: RouteState,
    node_port_ready: bool,
    gateway_programmed: bool,
    ready_endpoints: Option<usize>,
    backend_service: Option<String>,
    backend_port: Option<u16>,
    backend_supported: bool,
    worker_targets: usize,
    manual_override: bool,
    edge: crate::gateway_publication::EdgeStatus,
    dns: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum RouteState {
    Missing,
    AwaitingAcceptance,
    UnresolvedReferences,
    Conflicting,
    Accepted,
}

fn route_state<'a>(routes: &'a Value, host: &str) -> (Option<&'a Value>, RouteState) {
    let matches: Vec<_> = items(&routes["items"])
        .filter(|route| {
            route["metadata"]["namespace"] == PROJECT_NAMESPACE
                && route["metadata"]["deletionTimestamp"].is_null()
                && items(&route["spec"]["hostnames"]).any(|name| name == host)
                && items(&route["spec"]["parentRefs"]).any(parent_matches)
        })
        .collect();
    let [route] = matches.as_slice() else {
        return (
            None,
            if matches.is_empty() {
                RouteState::Missing
            } else {
                RouteState::Conflicting
            },
        );
    };
    let parent = items(&route["status"]["parents"])
        .find(|parent| parent["controllerName"] == CILIUM && parent_matches(&parent["parentRef"]));
    let generation = &route["metadata"]["generation"];
    let state = if let Some(parent) = parent
        && current_condition(&parent["conditions"], "Accepted", generation)
    {
        if current_condition(&parent["conditions"], "ResolvedRefs", generation) {
            RouteState::Accepted
        } else {
            RouteState::UnresolvedReferences
        }
    } else {
        RouteState::AwaitingAcceptance
    };
    (Some(*route), state)
}

async fn backend_resources(settings: &Settings, kubectl: &FilePath) -> Result<(Value, Value)> {
    tokio::try_join!(
        settings.get(kubectl, &["-n", PROJECT_NAMESPACE, "services"]),
        settings.get(kubectl, &["-n", PROJECT_NAMESPACE, "endpointslices"]),
    )
}

fn backend_reference(route: &Value) -> Option<(&str, u16)> {
    let spec = &route["spec"];
    let [_] = spec["hostnames"].as_array()?.as_slice() else {
        return None;
    };
    let [rule] = spec["rules"].as_array()?.as_slice() else {
        return None;
    };
    let [backend] = rule["backendRefs"].as_array()?.as_slice() else {
        return None;
    };
    if backend["namespace"]
        .as_str()
        .is_some_and(|name| name != PROJECT_NAMESPACE)
        || backend["group"]
            .as_str()
            .is_some_and(|group| !group.is_empty())
        || backend["kind"]
            .as_str()
            .is_some_and(|kind| kind != "Service")
        || backend["weight"].as_u64() == Some(0)
        || items(&rule["filters"]).next().is_some()
        || items(&backend["filters"]).next().is_some()
    {
        return None;
    }
    let port = u16::try_from(backend["port"].as_u64()?)
        .ok()
        .filter(|port| *port > 0)?;
    Some((backend["name"].as_str()?, port))
}

fn endpoint_count(route: &Value, resources: &(Value, Value)) -> Option<usize> {
    let (name, port) = backend_reference(route)?;
    let (services, slices) = resources;
    let service = items(&services["items"]).find(|item| {
        item["metadata"]["namespace"] == PROJECT_NAMESPACE
            && item["metadata"]["name"] == name
            && item["metadata"]["deletionTimestamp"].is_null()
    })?;
    let uid = service["metadata"]["uid"].as_str()?;
    let spec = &service["spec"];
    if spec["type"] != "ClusterIP"
        || spec["publishNotReadyAddresses"] == true
        || spec["clusterIP"]
            .as_str()
            .and_then(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
            .is_none()
        || spec["selector"]
            .as_object()
            .is_none_or(|labels| labels.is_empty())
    {
        return None;
    }
    let service_port = items(&spec["ports"])
        .find(|p| p["port"] == port && p["protocol"].as_str().unwrap_or("TCP") == "TCP")?;
    let port_name = service_port["name"].as_str().unwrap_or("");
    let numeric_target = match &service_port["targetPort"] {
        Value::String(name) if !name.is_empty() => None,
        Value::Null => Some(u64::from(port)),
        value => Some(value.as_u64().filter(|port| (1..=65535).contains(port))?),
    };
    Some(
        items(&slices["items"])
            .filter(|slice| {
                let metadata = &slice["metadata"];
                metadata["namespace"] == PROJECT_NAMESPACE
                    && metadata["deletionTimestamp"].is_null()
                    && metadata["labels"]["kubernetes.io/service-name"] == name
                    && metadata["labels"]["endpointslice.kubernetes.io/managed-by"]
                        == "endpointslice-controller.k8s.io"
                    && slice["addressType"] == "IPv4"
                    && items(&metadata["ownerReferences"]).any(|owner| {
                        owner["apiVersion"] == "v1"
                            && owner["kind"] == "Service"
                            && owner["name"] == name
                            && owner["uid"] == uid
                            && owner["controller"] == true
                    })
                    && items(&slice["ports"]).any(|p| {
                        p["name"].as_str().unwrap_or("") == port_name
                            && p["protocol"].as_str().unwrap_or("TCP") == "TCP"
                            && p["port"].as_u64().is_some_and(|p| {
                                (1..=65535).contains(&p)
                                    && numeric_target.is_none_or(|target| p == target)
                            })
                    })
            })
            .flat_map(|slice| items(&slice["endpoints"]))
            .filter(|endpoint| {
                endpoint["conditions"]["ready"] == true
                    && endpoint["conditions"]["terminating"] != true
                    && endpoint["targetRef"]["kind"] == "Pod"
                    && endpoint["targetRef"]["namespace"] == PROJECT_NAMESPACE
            })
            .flat_map(|endpoint| items(&endpoint["addresses"]))
            .filter_map(|address| address.as_str()?.parse::<std::net::Ipv4Addr>().ok())
            .collect::<BTreeSet<_>>()
            .len(),
    )
}

fn targets_for_route<'a>(
    route: &Value,
    resources: Option<&(Value, Value)>,
    candidates: &'a [SocketAddrV4],
) -> &'a [SocketAddrV4] {
    if resources
        .and_then(|resources| endpoint_count(route, resources))
        .is_some_and(|count| count > 0)
    {
        candidates
    } else {
        &[]
    }
}

pub(super) async fn diagnostics(State(app): State<App>) -> Result<Json<Connectivity>, ApiError> {
    let unavailable = (
        StatusCode::NOT_FOUND,
        "Project connectivity is not configured.",
    );
    let config = app.config.project_gateway.as_ref().ok_or(unavailable)?;
    let cluster = app.config.worker_cluster.as_ref().ok_or(unavailable)?;
    let kubectl = cluster.kubectl_path();
    let descriptions = gateway_resources(&app, config);
    let backends = backend_resources(config, kubectl);
    let app_config = Arc::clone(&app.config);
    let cloudflare = app.cloudflare.clone();
    let inventory = task::spawn_blocking(move || -> Result<_> {
        let (generation, policy) = edge::policy()?;
        let leases = app_config
            .dns
            .as_ref()
            .context("guest DHCP unavailable")?
            .active_leases()?;
        let linked = cloudflare
            .as_ref()
            .map(|integration| integration.status().map(|status| status.linked))
            .transpose()?;
        let confirmation =
            crate::gateway_publication::current(&mut crate::storage::connect()?, generation)?;
        Ok((
            policy,
            leases,
            worker_group::provisioned()?,
            edge::observed_vks_leases(&app_config.edge_dhcp_subnets)?,
            linked,
            confirmation,
        ))
    });
    let (descriptions, backends, inventory) = tokio::join!(descriptions, backends, inventory);
    let (gateway, service, routes, nodes) = descriptions.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Gateway status is temporarily unavailable.",
        )
    })?;
    let (policy, leases, jobs, managed, linked, confirmation) =
        inventory.map_err(internal)?.map_err(internal)?;
    let managed = verified_managed_leases(&app, managed).await;
    let port = node_port(&gateway, &service);
    let observed_at = crate::clock::epoch_seconds().map_err(internal)?;
    let sockets: Vec<_> = port
        .map(|port| targets(&nodes, &jobs, &leases, &managed, &cluster.node_pool, port))
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, candidate)| candidate.until > observed_at)
        .take(vmotter_edge::MAX_BALANCER_TARGETS)
        .map(|(socket, _)| socket)
        .collect();
    let hosts = config
        .hostnames
        .iter()
        .map(|hostname| {
            let (route, route_state) = route_state(&routes, hostname);
            let manual_override = policy.has_http_hostname(hostname);
            let eligible_targets = route
                .filter(|_| matches!(route_state, RouteState::Accepted) && !manual_override)
                .map_or(&[][..], |route| {
                    targets_for_route(route, backends.as_ref().ok(), &sockets)
                });
            let backend = route.and_then(backend_reference);
            HostStatus {
                hostname: hostname.clone(),
                route: route
                    .and_then(|value| value["metadata"]["name"].as_str())
                    .map(str::to_owned),
                route_state,
                node_port_ready: port.is_some(),
                gateway_programmed: current_condition(
                    &gateway["status"]["conditions"],
                    "Programmed",
                    &gateway["metadata"]["generation"],
                ),
                ready_endpoints: route
                    .zip(backends.as_ref().ok())
                    .and_then(|(route, backends)| endpoint_count(route, backends)),
                backend_service: backend.map(|(service, _)| service.to_owned()),
                backend_port: backend.map(|(_, port)| port),
                backend_supported: backend.is_some(),
                worker_targets: eligible_targets.len(),
                manual_override,
                edge: crate::gateway_publication::edge_status(
                    confirmation.as_ref(),
                    hostname,
                    eligible_targets,
                    observed_at,
                ),
                dns: linked
                    .as_ref()
                    .filter(|_| config.tunnel_id.is_some())
                    .map(|names| names.contains(hostname)),
            }
        })
        .collect();
    Ok(Json(Connectivity { observed_at, hosts }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diagnostics_reject_conflicting_names_and_stale_route_conditions() {
        let parent = json!({
            "name": GATEWAY_NAME, "namespace": GATEWAY_NAMESPACE, "sectionName": LISTENER,
            "group": "gateway.networking.k8s.io", "kind": "Gateway",
        });
        let mut route = json!({
            "metadata": {"namespace": PROJECT_NAMESPACE, "generation": 2},
            "spec": {"hostnames": ["web.example.net"], "parentRefs": [parent]},
            "status": {"parents": [{"controllerName": CILIUM, "parentRef": parent, "conditions": [
                {"type": "Accepted", "status": "True", "observedGeneration": 1},
                {"type": "ResolvedRefs", "status": "True", "observedGeneration": 2},
            ]}]}
        });
        let allowed = BTreeSet::from(["web.example.net".to_owned()]);
        assert!(accepted_routes(&json!({"items": [route]}), &allowed).is_empty());
        route["status"]["parents"][0]["conditions"][0]["observedGeneration"] = json!(2);
        assert_eq!(
            accepted_routes(&json!({"items": [route]}), &allowed)
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            ["web.example.net"]
        );
        assert!(accepted_routes(&json!({"items": [route, route]}), &allowed).is_empty());
    }

    #[test]
    fn endpoints_must_match_live_service_identity_and_exact_port() {
        let route = json!({"spec": {"hostnames": ["web.example.net"], "rules": [{"backendRefs": [
            {"name": "web", "port": 80}
        ]}]}});
        let mut services = json!({"items": [{
            "metadata": {"namespace": PROJECT_NAMESPACE, "name": "web", "uid": "current"},
            "spec": {"type": "ClusterIP", "clusterIP": "10.96.20.1", "selector": {"app": "web"},
                "ports": [{"name": "http", "port": 80, "targetPort": 8080}]}
        }]});
        let slice = |owner: &str, port: u16, label: &str, endpoints: Value| {
            json!({
                "metadata": {"namespace": PROJECT_NAMESPACE,
                    "labels": {"kubernetes.io/service-name": "web",
                        "endpointslice.kubernetes.io/managed-by": "endpointslice-controller.k8s.io"},
                    "ownerReferences": [{"kind":"Service","apiVersion":"v1","name":"web", "controller":true,"uid":owner}]},
                "addressType":"IPv4", "ports":[{"name":label,"port":port,"protocol":"TCP"}],
                "endpoints": endpoints,
            })
        };
        let endpoint = |address: &str, ready: bool, terminating: bool| {
            json!({
                "addresses":[address], "conditions":{"ready":ready,"terminating":terminating},
                "targetRef":{"kind":"Pod","namespace":PROJECT_NAMESPACE}
            })
        };
        let slices = json!({"items": [
            slice("current", 8080, "http", json!([endpoint("10.72.0.2", true, false),
                endpoint("10.72.0.2", true, false), endpoint("10.72.0.3", false, false),
                endpoint("10.72.0.4", true, true)])),
            slice("deleted", 8080, "http", json!([endpoint("10.72.0.5", true, false)])),
            slice("current", 9090, "http", json!([endpoint("10.72.0.6", true, false)])),
            slice("current", 8080, "other", json!([endpoint("10.72.0.7", true, false)]))
        ]});
        let candidates = ["172.29.40.94:32526".parse().unwrap()];
        let resources = (services.clone(), slices.clone());
        assert_eq!(endpoint_count(&route, &resources), Some(1));
        assert_eq!(
            targets_for_route(&route, Some(&resources), &candidates),
            candidates
        );
        assert!(targets_for_route(&route, None, &candidates).is_empty());
        services["items"][0]["spec"]["ports"][0]["targetPort"] = json!("container-http");
        assert_eq!(
            endpoint_count(&route, &(services.clone(), slices.clone())),
            Some(2)
        );
        services["items"][0]["metadata"]["uid"] = json!("newer");
        assert_eq!(endpoint_count(&route, &(services, slices)), Some(0));
    }
}
