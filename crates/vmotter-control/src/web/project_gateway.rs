use super::*;
use crate::dns::ActiveLease;
use std::{
    collections::{BTreeSet, HashMap},
    net::SocketAddrV4,
};
use vmotter_edge::{HttpLoadBalancer, RouteValidity};

mod vpc;
pub(super) use vpc::{extend_vpc_bundle, vpc_gateway_name, vpc_hostname, vpc_route_constraints};

pub(super) const GATEWAY_NAMESPACE: &str = "vmotter-gateway";
const GATEWAY_NAME: &str = "project-default";
const GATEWAY_CLASS: &str = "vmotter-private-nodeport";
pub(super) const LISTENER: &str = "web";
const CILIUM: &str = "io.cilium/gateway-controller";
const GATEWAY_READER: &str = "vmotter-edge-gateway-reader";

#[derive(Clone, Copy)]
struct GatewayBinding<'a> {
    name: &'a str,
    namespace: &'a str,
    project_namespace: &'a str,
    hostname: Option<&'a str>,
}

const DEFAULT_BINDING: GatewayBinding<'static> = GatewayBinding {
    name: GATEWAY_NAME,
    namespace: GATEWAY_NAMESPACE,
    project_namespace: PROJECT_NAMESPACE,
    hostname: None,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    reader_kubeconfig: PathBuf,
    pub(super) hostnames: BTreeSet<String>,
    pub(super) tunnel_id: Option<Uuid>,
    public_dns_region: Option<String>,
    #[serde(default)]
    pub(super) vpcs: BTreeMap<Uuid, String>,
}

impl Settings {
    pub(super) fn hostnames(&self) -> impl Iterator<Item = &str> {
        self.hostnames.iter().chain(self.vpcs.values()).map(String::as_str)
    }

    pub(super) fn dns_publication(&self) -> Option<crate::cloudflare::GatewayDns<'_>> {
        self.public_dns_region.as_deref().map(crate::cloudflare::GatewayDns::Region)
            .or_else(|| self.tunnel_id.map(crate::cloudflare::GatewayDns::Tunnel))
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.public_dns_region.as_deref().is_none_or(crate::dns::valid_region)
                && !(self.tunnel_id.is_some() && self.public_dns_region.is_some()),
            "configure either a Gateway tunnel or a valid public DNS region"
        );
        ensure!(
            !self.tunnel_id.is_some_and(|id| id.is_nil()),
            "use a real Gateway tunnel ID"
        );
        ensure!(
            self.reader_kubeconfig.is_absolute(),
            "use an absolute Gateway reader kubeconfig path"
        );
        ensure!(
            (!self.hostnames.is_empty() || !self.vpcs.is_empty())
                && self.hostnames.len() + self.vpcs.len() <= 32
                && self
                    .hostnames
                    .iter()
                    .chain(self.vpcs.values())
                    .all(|host| vmotter_edge::valid_hostname(host) && host.contains('.')),
            "configure 1 to 32 exact project Gateway hostnames"
        );
        let names: BTreeSet<_> = self.hostnames.iter().chain(self.vpcs.values()).collect();
        ensure!(
            names.len() == self.hostnames.len() + self.vpcs.len()
                && self.vpcs.keys().all(|vpc| !vpc.is_nil()),
            "use distinct Gateway hostnames and valid VPC IDs"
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

fn vpc_programmed(gateway: &Value) -> bool {
    let conditions = &gateway["status"]["conditions"];
    let generation = &gateway["metadata"]["generation"];
    current_condition(conditions, "Programmed", generation)
        // Cilium 1.19 can report this after creating the NodePort and Envoy config.
        // Edge supplies the public address for this gateway.
        || (generation.is_u64()
            && items(&gateway["spec"]["addresses"]).next().is_none()
            && items(conditions).any(|condition| {
                condition["type"] == "Programmed"
                    && condition["status"] == "False"
                    && condition["reason"] == "AddressNotAssigned"
                    && condition["observedGeneration"] == *generation
            }))
}

fn node_port(binding: GatewayBinding<'_>, gateway: &Value, service: &Value) -> Option<u16> {
    let uid = gateway["metadata"]["uid"].as_str()?;
    let generation = &gateway["metadata"]["generation"];
    let listener = items(&gateway["spec"]["listeners"]).find(|item| item["name"] == LISTENER)?;
    let listener_status =
        items(&gateway["status"]["listeners"]).find(|item| item["name"] == LISTENER)?;
    if gateway["metadata"]["name"] != binding.name
        || gateway["metadata"]["namespace"] != binding.namespace
        || gateway["spec"]["gatewayClassName"] != GATEWAY_CLASS
        || listener["protocol"] != "HTTP"
        || listener["port"] != 80
        || binding.hostname.is_some_and(|host| {
            listener["hostname"] != host
                || items(&gateway["spec"]["listeners"]).count() != 1
                || listener["allowedRoutes"]["namespaces"]["from"] != "Selector"
                || listener["allowedRoutes"]["namespaces"]["selector"]
                    != serde_json::json!({"matchLabels": {"kubernetes.io/metadata.name": binding.project_namespace}})
                || listener["allowedRoutes"]["kinds"]
                    != serde_json::json!([{"kind":"HTTPRoute","group":"gateway.networking.k8s.io"}])
                || !vpc_programmed(gateway)
        })
        || !gateway["metadata"]["deletionTimestamp"].is_null()
        || !service["metadata"]["deletionTimestamp"].is_null()
        || !current_condition(&gateway["status"]["conditions"], "Accepted", generation)
        || !current_condition(&listener_status["conditions"], "Accepted", generation)
        || !current_condition(&listener_status["conditions"], "ResolvedRefs", generation)
        || service["spec"]["type"] != "NodePort"
        || !items(&service["metadata"]["ownerReferences"]).any(|owner| {
            owner["apiVersion"] == "gateway.networking.k8s.io/v1"
                && owner["kind"] == "Gateway"
                && owner["name"] == binding.name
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

fn parent_matches(binding: GatewayBinding<'_>, parent: &Value) -> bool {
    parent["name"] == binding.name
        && parent["namespace"] == binding.namespace
        && parent["sectionName"] == LISTENER
        && parent["group"] == "gateway.networking.k8s.io"
        && parent["kind"] == "Gateway"
}

fn accepted_routes<'a>(
    binding: GatewayBinding<'_>,
    routes: &'a Value,
    allowed: &'a BTreeSet<String>,
) -> BTreeMap<&'a str, &'a Value> {
    allowed
        .iter()
        .filter_map(|host| match route_state(binding, routes, host) {
            (Some(route), RouteState::Accepted) => Some((host.as_str(), route)),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Candidate {
    until: u64,
    managed: Option<(Uuid, Uuid)>,
    replacement: bool,
}

struct GatewayInventory {
    nodes: Value,
    jobs: Vec<Job>,
    managed: HashMap<Uuid, edge::ManagedLease>,
    replacement: Option<Uuid>,
}

#[derive(Clone, Copy)]
enum TargetScope<'a> {
    Shared(&'a BTreeMap<Uuid, String>),
    Vpc { project: &'a str, id: Uuid },
}

impl<'a> TargetScope<'a> {
    fn project(self) -> &'a str {
        match self {
            Self::Shared(_) => jobs::DEFAULT_PROJECT,
            Self::Vpc { project, .. } => project,
        }
    }

    fn allows(self, lease: Option<&edge::ManagedLease>) -> bool {
        match self {
            Self::Shared(vpcs) => lease.is_none_or(|lease| !vpcs.contains_key(&lease.vpc)),
            Self::Vpc { id, .. } => lease.is_some_and(|lease| lease.vpc == id),
        }
    }
}

fn targets(
    inventory: &GatewayInventory,
    leases: &HashMap<Uuid, ActiveLease>,
    pool: &str,
    port: u16,
    scope: TargetScope<'_>,
) -> BTreeMap<SocketAddrV4, Candidate> {
    let mut addresses = BTreeMap::new();
    for job in &inventory.jobs {
        let Some(group) = job.worker_group_id.as_deref() else {
            continue;
        };
        if job.project_id != scope.project()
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
        let lease = inventory.managed.get(&vm);
        if !scope.allows(lease) {
            continue;
        }
        let expected_subnet = lease.map(|lease| lease.subnet.to_string());
        let placement = lease.map(|lease| worker_cluster::Placement {
            project: &job.project_id,
            group,
            vpc: lease.vpc,
            subnet: lease.subnet,
        });
        let live = items(&inventory.nodes["items"]).any(|node| {
            let labels = &node["metadata"]["labels"];
            node["metadata"]["name"] == job.name
                && node["metadata"]["uid"] == uid
                && node["metadata"]["deletionTimestamp"].is_null()
                && labels["vmotter.io/worker"] == vm_label
                && labels["vmotter.io/worker-group"] == group
                && placement
                    .as_ref()
                    .is_none_or(|placement| placement.matches(labels))
                && match expected_subnet.as_deref() {
                    Some(subnet) => {
                        labels[worker_cluster::DATA_SUBNET_LABEL].as_str() == Some(subnet)
                    }
                    None => {
                        job.network_port_id.is_none()
                            && labels.get(worker_cluster::DATA_SUBNET_LABEL).is_none()
                    }
                }
                && labels["apps.openyurt.io/nodepool"] == pool
                && labels
                    .get("node-role.kubernetes.io/control-plane")
                    .is_none()
                && labels.get("node-role.kubernetes.io/master").is_none()
                && items(&node["status"]["conditions"])
                    .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
        });
        if !live {
            continue;
        }
        if let Some(lease) = lease {
            addresses.insert(
                SocketAddrV4::new(lease.address, port),
                Candidate {
                    until: lease.expires_at,
                    managed: Some((lease.vpc, lease.subnet)),
                    replacement: inventory.replacement == Some(job.id),
                },
            );
        } else if job.network_port_id.is_none()
            && let Some(lease) = leases.get(&vm)
        {
            addresses.insert(
                SocketAddrV4::new(lease.address, port),
                Candidate {
                    until: lease.expires_at,
                    managed: None,
                    replacement: inventory.replacement == Some(job.id),
                },
            );
        }
    }
    if matches!(scope, TargetScope::Vpc { .. }) {
        return addresses;
    }
    let vpcs: BTreeSet<_> = addresses
        .values()
        .filter_map(|candidate| candidate.managed.map(|(vpc, _)| vpc))
        .collect();
    if vpcs.len() == 1 {
        addresses.retain(|_, candidate| candidate.managed.is_some());
    } else {
        // Until the cluster has tenant-specific Gateways, never combine their backends.
        addresses.retain(|_, candidate| candidate.managed.is_none());
    }
    addresses
}

fn limited_targets(
    candidates: BTreeMap<SocketAddrV4, Candidate>,
    now: u64,
) -> Vec<(SocketAddrV4, Candidate)> {
    let mut eligible: Vec<_> = candidates
        .into_iter()
        .filter(|(_, candidate)| candidate.until > now)
        .collect();
    eligible.sort_by_key(|(_, candidate)| !candidate.replacement);
    eligible.truncate(vmotter_edge::MAX_BALANCER_TARGETS);
    eligible
}

async fn gateway_entry_point(
    config: &Settings,
    kubectl: &FilePath,
    binding: GatewayBinding<'_>,
) -> Result<(Value, Value)> {
    let service_name = format!("cilium-gateway-{}", binding.name);
    let gateway_args = ["-n", binding.namespace, "gateway", binding.name];
    let service_args = ["-n", binding.namespace, "service", &service_name];
    let gateway = config.get(kubectl, &gateway_args);
    let service = config.get(kubectl, &service_args);
    tokio::try_join!(gateway, service)
}

async fn gateway_resources(app: &App, config: &Settings) -> Result<(Value, Value, Value, Value)> {
    let kubectl = app
        .config
        .worker_cluster
        .as_ref()
        .context("project Gateway cluster is unavailable")?
        .kubectl_path();
    let entry_point = gateway_entry_point(config, kubectl, DEFAULT_BINDING);
    let routes = config.get(kubectl, &["-n", PROJECT_NAMESPACE, "httproutes"]);
    let nodes = config.get(kubectl, &["nodes", "-l", "vmotter.io/worker"]);
    let ((gateway, service), routes, nodes) = tokio::try_join!(entry_point, routes, nodes)?;
    Ok((gateway, service, routes, nodes))
}

fn vpc_binding<'a>(name: &'a str, namespace: &'a str, hostname: &'a str) -> GatewayBinding<'a> {
    GatewayBinding {
        name,
        namespace: GATEWAY_NAMESPACE,
        project_namespace: namespace,
        hostname: Some(hostname),
    }
}

pub(super) async fn verified_node_port(app: &App, subnet: Uuid) -> Result<u16> {
    let config = app
        .config
        .project_gateway
        .as_ref()
        .context("project Gateway is not configured")?;
    let kubectl = app
        .config
        .worker_cluster
        .as_ref()
        .context("project Gateway cluster is unavailable")?
        .kubectl_path();
    let (vpc, project, _) = super::vks_network::prefix(app, subnet, None).await?;
    if let Some(hostname) = config.vpcs.get(&vpc) {
        let name = vpc_gateway_name(vpc);
        let namespace = super::vks_project_policy::namespace(vpc);
        let binding = vpc_binding(&name, &namespace, hostname);
        let ((gateway, service), ()) = tokio::try_join!(
            gateway_entry_point(config, kubectl, binding),
            super::vks_network::verify(app, subnet, Some(&project)),
        )?;
        return node_port(binding, &gateway, &service)
            .context("the VPC Gateway-owned NodePort is not ready");
    }
    ensure!(
        project == jobs::DEFAULT_PROJECT && !config.hostnames.is_empty(),
        "no Gateway is assigned to the VKS subnet"
    );
    let ((gateway, service), ()) = tokio::try_join!(
        gateway_entry_point(config, kubectl, DEFAULT_BINDING),
        super::vks_network::verify(app, subnet, Some(&project)),
    )?;
    node_port(DEFAULT_BINDING, &gateway, &service)
        .context("the Gateway-owned NodePort is not ready")
}

async fn verified_managed_leases(
    app: &App,
    mut leases: HashMap<Uuid, edge::ManagedLease>,
) -> HashMap<Uuid, edge::ManagedLease> {
    let candidates: BTreeSet<_> = leases.values().map(|lease| lease.subnet).collect();
    for subnet in candidates {
        if let Err(error) = super::vks_network::verify(app, subnet, None).await {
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
    let kubectl = cluster.kubectl_path();
    let subnets = app.config.edge_dhcp_subnets.clone();
    let inventory = task::spawn_blocking(move || -> Result<_> {
        let managed = if supports_managed {
            edge::observed_vks_leases(&subnets)?
        } else {
            HashMap::new()
        };
        Ok((
            worker_group::provisioned()?,
            managed,
            worker_rollout::active_gateway_replacement()?,
        ))
    });
    let inventory = async {
        let (jobs, mut managed, replacement) = inventory.await??;
        // Only these workers can be selected by targets(). Unrelated leases
        // must not add subnet verification calls to every policy request.
        let workers: BTreeSet<_> = jobs.iter().filter_map(instance_uuid).collect();
        managed.retain(|vm, _| workers.contains(vm));
        let managed = verified_managed_leases(app, managed).await;
        Ok::<_, anyhow::Error>((jobs, managed, replacement))
    };
    let (nodes, (jobs, managed, replacement)) = tokio::try_join!(
        config.get(kubectl, &["nodes", "-l", "vmotter.io/worker"]),
        inventory
    )?;
    let mut pending = tokio::task::JoinSet::new();
    let observed = Arc::new(GatewayInventory {
        nodes,
        jobs,
        managed,
        replacement,
    });
    let mut scopes = Vec::new();
    if !config.hostnames.is_empty() {
        scopes.push(None);
    }
    if supports_managed {
        scopes.extend(config.vpcs.keys().copied().map(Some));
    }
    let shared_leases = Arc::new(leases.clone());
    for scope in scopes {
        let app = app.clone();
        let observed = observed.clone();
        let shared_leases = shared_leases.clone();
        pending.spawn(async move {
            observed_scope(&app, &observed, &shared_leases, scope, observed_at).await
        });
    }
    let mut routes = Vec::new();
    let mut approvals = BTreeMap::new();
    while let Some(result) = pending.join_next().await {
        match result {
            Ok(Ok((entries, permissions))) => {
                routes.extend(entries);
                approvals.extend(permissions);
            }
            Ok(Err(error)) => eprintln!("VMOtter VKS Gateway observation: {error:#}"),
            Err(error) => eprintln!("VMOtter VKS Gateway task: {error}"),
        }
    }
    routes.sort_by(|left, right| left.hostname.cmp(&right.hostname));
    Ok((routes, approvals))
}

async fn observed_scope(
    app: &App,
    inventory: &GatewayInventory,
    leases: &HashMap<Uuid, ActiveLease>,
    vpc: Option<Uuid>,
    observed_at: u64,
) -> Result<(Vec<HttpLoadBalancer>, BTreeMap<SocketAddrV4, Uuid>)> {
    let config = app
        .config
        .project_gateway
        .as_ref()
        .context("VKS Gateway is unavailable")?;
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .context("VKS cluster is unavailable")?;
    let kubectl = cluster.kubectl_path();
    let name;
    let namespace;
    let (allowed, owner, binding) = if let Some(vpc) = vpc {
        let hostname = config
            .vpcs
            .get(&vpc)
            .context("VKS Gateway hostname is unavailable")?;
        ensure!(
            app.config
                .project_access
                .as_ref()
                .is_some_and(|access| access.worker_vpcs.contains(&vpc)),
            "VKS Gateway VPC is unavailable for worker provisioning"
        );
        let vpcs = super::vks_project_policy::eligible_vpcs(&app.config, None, Some(vpc))
            .await
            .map_err(|_| anyhow::anyhow!("VKS Gateway VPC lookup failed"))?;
        let owner = vpcs
            .into_iter()
            .next()
            .context("VKS Gateway VPC is unavailable")?
            .project;
        super::project_access::verify_vpc_policies(app, &owner, vpc).await?;
        name = vpc_gateway_name(vpc);
        namespace = super::vks_project_policy::namespace(vpc);
        let binding = vpc_binding(&name, &namespace, hostname);
        (
            BTreeSet::from([hostname.clone()]),
            Some((owner, vpc)),
            binding,
        )
    } else {
        (config.hostnames.clone(), None, DEFAULT_BINDING)
    };
    let args = ["-n", binding.project_namespace, "httproutes"];
    let ((gateway, service), routes, backends) = tokio::try_join!(
        gateway_entry_point(config, kubectl, binding),
        config.get(kubectl, &args),
        backend_resources(config, kubectl, binding.project_namespace),
    )?;
    let port =
        node_port(binding, &gateway, &service).context("VKS Gateway NodePort is not ready")?;
    let scope = match &owner {
        Some((project, id)) => TargetScope::Vpc { project, id: *id },
        None => TargetScope::Shared(&config.vpcs),
    };
    let boundary = observed_at / 5 * 5;
    let from = boundary.saturating_sub(5);
    let now = crate::clock::epoch_seconds()?;
    let candidates = limited_targets(
        targets(inventory, leases, &cluster.node_pool, port, scope),
        now,
    );
    let until = candidates
        .iter()
        .map(|(_, candidate)| candidate.until)
        .fold(boundary.saturating_add(60), u64::min);
    let targets: Vec<_> = if until > now {
        candidates.iter().map(|(address, _)| *address).collect()
    } else {
        Vec::new()
    };
    let routes: Vec<_> = accepted_routes(binding, &routes, &allowed)
        .into_iter()
        .map(|(hostname, route)| {
            let targets =
                targets_for_route(binding.project_namespace, route, Some(&backends), &targets)
                    .to_vec();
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
    let approvals = candidates
        .into_iter()
        .filter_map(|(socket, candidate)| {
            let (_, subnet) = candidate.managed?;
            routes
                .iter()
                .any(|route| route.targets.contains(&socket))
                .then_some((socket, subnet))
        })
        .collect();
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

fn route_state<'a>(
    binding: GatewayBinding<'_>,
    routes: &'a Value,
    host: &str,
) -> (Option<&'a Value>, RouteState) {
    let matches: Vec<_> = items(&routes["items"])
        .filter(|route| {
            route["metadata"]["namespace"] == binding.project_namespace
                && route["metadata"]["deletionTimestamp"].is_null()
                && items(&route["spec"]["hostnames"]).any(|name| name == host)
                && items(&route["spec"]["parentRefs"]).any(|parent| parent_matches(binding, parent))
                && (binding.hostname.is_none()
                    || (items(&route["spec"]["parentRefs"]).count() == 1
                        && items(&route["spec"]["parentRefs"])
                            .all(|parent| parent["port"].is_null())))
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
    let parent = items(&route["status"]["parents"]).find(|parent| {
        parent["controllerName"] == CILIUM && parent_matches(binding, &parent["parentRef"])
    });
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

async fn backend_resources(
    settings: &Settings,
    kubectl: &FilePath,
    namespace: &str,
) -> Result<(Value, Value)> {
    let services = ["-n", namespace, "services"];
    let slices = ["-n", namespace, "endpointslices"];
    tokio::try_join!(
        settings.get(kubectl, &services),
        settings.get(kubectl, &slices)
    )
}

fn backend_reference<'a>(namespace: &str, route: &'a Value) -> Option<(&'a str, u16)> {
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
        .is_some_and(|name| name != namespace)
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

fn endpoint_count(namespace: &str, route: &Value, resources: &(Value, Value)) -> Option<usize> {
    let (name, port) = backend_reference(namespace, route)?;
    let (services, slices) = resources;
    let service = items(&services["items"]).find(|item| {
        item["metadata"]["namespace"] == namespace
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
                metadata["namespace"] == namespace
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
                    && endpoint["targetRef"]["namespace"] == namespace
            })
            .flat_map(|endpoint| items(&endpoint["addresses"]))
            .filter_map(|address| address.as_str()?.parse::<std::net::Ipv4Addr>().ok())
            .collect::<BTreeSet<_>>()
            .len(),
    )
}

fn targets_for_route<'a>(
    namespace: &str,
    route: &Value,
    resources: Option<&(Value, Value)>,
    candidates: &'a [SocketAddrV4],
) -> &'a [SocketAddrV4] {
    if resources
        .and_then(|resources| endpoint_count(namespace, route, resources))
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
        "Connectivity is not configured.",
    );
    let config = app.config.project_gateway.as_ref().ok_or(unavailable)?;
    let cluster = app.config.worker_cluster.as_ref().ok_or(unavailable)?;
    let kubectl = cluster.kubectl_path();
    let descriptions = gateway_resources(&app, config);
    let backends = backend_resources(config, kubectl, PROJECT_NAMESPACE);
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
            worker_rollout::active_gateway_replacement()?,
        ))
    });
    let (descriptions, backends, inventory) = tokio::join!(descriptions, backends, inventory);
    let (gateway, service, routes, nodes) = descriptions.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Gateway status is temporarily unavailable.",
        )
    })?;
    let (policy, leases, jobs, managed, linked, confirmation, replacement) =
        inventory.map_err(internal)?.map_err(internal)?;
    let managed = verified_managed_leases(&app, managed).await;
    let port = node_port(DEFAULT_BINDING, &gateway, &service);
    let observed_at = crate::clock::epoch_seconds().map_err(internal)?;
    let inventory = GatewayInventory {
        nodes,
        jobs,
        managed,
        replacement,
    };
    let sockets: Vec<_> = port
        .map(|port| {
            limited_targets(
                targets(
                    &inventory,
                    &leases,
                    &cluster.node_pool,
                    port,
                    TargetScope::Shared(&config.vpcs),
                ),
                observed_at,
            )
        })
        .unwrap_or_default()
        .into_iter()
        .map(|(socket, _)| socket)
        .collect();
    let hosts = config
        .hostnames
        .iter()
        .map(|hostname| {
            let (route, route_state) = route_state(DEFAULT_BINDING, &routes, hostname);
            let manual_override = policy.has_http_hostname(hostname);
            let eligible_targets = route
                .filter(|_| matches!(route_state, RouteState::Accepted) && !manual_override)
                .map_or(&[][..], |route| {
                    targets_for_route(PROJECT_NAMESPACE, route, backends.as_ref().ok(), &sockets)
                });
            let backend = route.and_then(|route| backend_reference(PROJECT_NAMESPACE, route));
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
                    .and_then(|(route, backends)| {
                        endpoint_count(PROJECT_NAMESPACE, route, backends)
                    }),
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
                    .filter(|_| config.dns_publication().is_some())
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
    fn active_replacement_keeps_one_slot_even_at_edge_target_capacity() {
        let replacement = SocketAddrV4::new("172.30.1.30".parse().unwrap(), 30333);
        let mut candidates: BTreeMap<_, _> = (2..=30)
            .map(|last| {
                (
                    SocketAddrV4::new(std::net::Ipv4Addr::new(172, 30, 1, last), 30333),
                    Candidate {
                        until: 120,
                        managed: None,
                        replacement: last == 30,
                    },
                )
            })
            .collect();
        assert_eq!(
            limited_targets(candidates.clone(), 110).first().unwrap().0,
            replacement
        );
        candidates.get_mut(&replacement).unwrap().until = 110;
        let eligible = limited_targets(candidates, 110);
        assert_eq!(eligible.len(), vmotter_edge::MAX_BALANCER_TARGETS);
        assert!(!eligible.iter().any(|(address, _)| *address == replacement));
    }

    #[test]
    fn scoped_route_targets_cannot_fall_back_to_the_shared_network() {
        let vpc = Uuid::new_v4();
        let other_vpc = Uuid::new_v4();
        let lease = |vpc| edge::ManagedLease {
            vpc,
            subnet: Uuid::new_v4(),
            address: "172.30.1.2".parse().unwrap(),
            expires_at: 120,
        };
        let scoped = TargetScope::Vpc {
            project: "project-a",
            id: vpc,
        };
        let dedicated = BTreeMap::from([(vpc, "web.example.net".to_owned())]);
        let shared = TargetScope::Shared(&dedicated);
        assert_eq!(scoped.project(), "project-a");
        assert!(scoped.allows(Some(&lease(vpc))));
        assert!(!scoped.allows(Some(&lease(other_vpc))));
        assert!(!scoped.allows(None));
        assert!(!shared.allows(Some(&lease(vpc))));
        assert!(shared.allows(Some(&lease(other_vpc))));
        assert!(shared.allows(None));
    }

    #[test]
    fn vpc_gateway_requires_its_exact_listener_service_and_route_bindings() {
        let binding = vpc_binding("vpc-a", "project-a", "web.example.net");
        let condition = |name| json!({"type":name,"status":"True","observedGeneration":2});
        let gateway = json!({
            "metadata":{"namespace":GATEWAY_NAMESPACE,"name":binding.name,"uid":"gateway-uid","generation":2},
            "spec":{"gatewayClassName":GATEWAY_CLASS,"listeners":[{
                "name":LISTENER,"hostname":"web.example.net","port":80,"protocol":"HTTP",
                "allowedRoutes":{"namespaces":{"from":"Selector","selector":{
                    "matchLabels":{"kubernetes.io/metadata.name":"project-a"}}},
                    "kinds":[{"group":"gateway.networking.k8s.io","kind":"HTTPRoute"}]}
            }]},
            "status":{"conditions":[condition("Accepted"),condition("Programmed")],
                "listeners":[{"name":LISTENER,"conditions":[condition("Accepted"),condition("ResolvedRefs")]}]}
        });
        let service = json!({
            "metadata":{"ownerReferences":[{"apiVersion":"gateway.networking.k8s.io/v1","kind":"Gateway",
                "name":binding.name,"uid":"gateway-uid","controller":true}]},
            "spec":{"type":"NodePort","ports":[{"port":80,"nodePort":30333,"protocol":"TCP"}]}
        });
        assert_eq!(node_port(binding, &gateway, &service), Some(30333));
        let mut no_address = gateway.clone();
        no_address["status"]["conditions"][1] = json!({
            "type":"Programmed","status":"False","reason":"AddressNotAssigned","observedGeneration":2
        });
        assert_eq!(node_port(binding, &no_address, &service), Some(30333));
        no_address["status"]["conditions"][1]["reason"] = json!("NoResources");
        assert!(node_port(binding, &no_address, &service).is_none());
        let mut altered = gateway.clone();
        altered["spec"]["listeners"][0]["allowedRoutes"]["namespaces"]["selector"]["matchLabels"]
            ["kubernetes.io/metadata.name"] = json!("project-b");
        assert!(node_port(binding, &altered, &service).is_none());
        let mut altered = service.clone();
        altered["metadata"]["ownerReferences"][0]["uid"] = json!("recreated");
        assert!(node_port(binding, &gateway, &altered).is_none());

        let parent = json!({"namespace":GATEWAY_NAMESPACE,"name":binding.name,"sectionName":LISTENER,
            "group":"gateway.networking.k8s.io","kind":"Gateway"});
        let mut route = json!({
            "metadata":{"name":"web","namespace":"project-a","generation":2},
            "spec":{"hostnames":["web.example.net"],"parentRefs":[parent]},
            "status":{"parents":[{"controllerName":CILIUM,"parentRef":parent,
                "conditions":[condition("Accepted"),condition("ResolvedRefs")]}]}
        });
        let allowed = BTreeSet::from(["web.example.net".to_owned()]);
        assert_eq!(
            accepted_routes(binding, &json!({"items":[route]}), &allowed).len(),
            1
        );
        route["spec"]["parentRefs"][0]["port"] = json!(80);
        assert!(accepted_routes(binding, &json!({"items":[route]}), &allowed).is_empty());
        route["spec"]["parentRefs"][0]
            .as_object_mut()
            .unwrap()
            .remove("port");
        route["metadata"]["namespace"] = json!("project-b");
        assert!(accepted_routes(binding, &json!({"items":[route]}), &allowed).is_empty());
    }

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
        assert!(accepted_routes(DEFAULT_BINDING, &json!({"items": [route]}), &allowed).is_empty());
        route["status"]["parents"][0]["conditions"][0]["observedGeneration"] = json!(2);
        assert_eq!(
            accepted_routes(DEFAULT_BINDING, &json!({"items": [route]}), &allowed)
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            ["web.example.net"]
        );
        assert!(
            accepted_routes(DEFAULT_BINDING, &json!({"items": [route, route]}), &allowed)
                .is_empty()
        );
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
        assert_eq!(
            endpoint_count(PROJECT_NAMESPACE, &route, &resources),
            Some(1)
        );
        assert_eq!(
            targets_for_route(PROJECT_NAMESPACE, &route, Some(&resources), &candidates),
            candidates
        );
        assert!(targets_for_route(PROJECT_NAMESPACE, &route, None, &candidates).is_empty());
        services["items"][0]["spec"]["ports"][0]["targetPort"] = json!("container-http");
        assert_eq!(
            endpoint_count(
                PROJECT_NAMESPACE,
                &route,
                &(services.clone(), slices.clone())
            ),
            Some(2)
        );
        services["items"][0]["metadata"]["uid"] = json!("newer");
        assert_eq!(
            endpoint_count(PROJECT_NAMESPACE, &route, &(services, slices)),
            Some(0)
        );
    }
}
