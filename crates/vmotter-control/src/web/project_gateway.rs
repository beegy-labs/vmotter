use super::*;
use crate::dns::ActiveLease;
use std::{
    collections::{BTreeSet, HashMap},
    net::SocketAddrV4,
};
use vmotter_edge::{HttpLoadBalancer, RouteValidity};

const PROJECT_NAMESPACE: &str = "vmotter-project-default";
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

    async fn get(&self, kubectl: &FilePath, args: &[&str]) -> Result<Value> {
        let output = timeout(
            Duration::from_secs(6),
            Command::new(kubectl)
                .arg("--kubeconfig")
                .arg(&self.reader_kubeconfig)
                .args(["--request-timeout=5s", "get", "-o", "json"])
                .args(args)
                .kill_on_drop(true)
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
    if gateway["metadata"]["name"] != GATEWAY_NAME
        || gateway["metadata"]["namespace"] != GATEWAY_NAMESPACE
        || gateway["spec"]["gatewayClassName"] != GATEWAY_CLASS
        || listener["protocol"] != "HTTP"
        || listener["port"] != 80
        || !gateway["metadata"]["deletionTimestamp"].is_null()
        || !service["metadata"]["deletionTimestamp"].is_null()
        || !current_condition(&gateway["status"]["conditions"], "Accepted", generation)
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

fn targets(
    nodes: &Value,
    jobs: &[Job],
    leases: &HashMap<Uuid, ActiveLease>,
    pool: &str,
    port: u16,
) -> BTreeMap<SocketAddrV4, u64> {
    let mut addresses = BTreeMap::new();
    for job in jobs {
        if job.project_id != "default"
            || job.worker_group_id.as_deref() != Some("default")
            || job.deletion_state.is_some()
            || !job.worker_node_ready
        {
            continue;
        }
        let (Some(vm), Some(uid)) = (instance_uuid(job), job.worker_node_uid.as_deref()) else {
            continue;
        };
        let vm_label = vm.to_string();
        let live = items(&nodes["items"]).any(|node| {
            let labels = &node["metadata"]["labels"];
            node["metadata"]["name"] == job.name
                && node["metadata"]["uid"] == uid
                && node["metadata"]["deletionTimestamp"].is_null()
                && labels["vmotter.io/worker"] == vm_label
                && labels["vmotter.io/worker-group"] == "default"
                && labels["apps.openyurt.io/nodepool"] == pool
                && labels
                    .get("node-role.kubernetes.io/control-plane")
                    .is_none()
                && labels.get("node-role.kubernetes.io/master").is_none()
                && items(&node["status"]["conditions"])
                    .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
        });
        if live && let Some(lease) = leases.get(&vm) {
            addresses.insert(SocketAddrV4::new(lease.address, port), lease.expires_at);
        }
    }
    addresses
}

async fn gateway_resources(app: &App, config: &Settings) -> Result<(Value, Value, Value, Value)> {
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .context("project Gateway cluster is unavailable")?;
    let kubectl = cluster.kubectl_path();
    let gateway = config.get(kubectl, &["-n", GATEWAY_NAMESPACE, "gateway", GATEWAY_NAME]);
    let service = config.get(
        kubectl,
        &[
            "-n",
            GATEWAY_NAMESPACE,
            "service",
            "cilium-gateway-project-default",
        ],
    );
    let routes = config.get(kubectl, &["-n", PROJECT_NAMESPACE, "httproutes"]);
    let nodes = config.get(kubectl, &["nodes", "-l", "vmotter.io/worker-group=default"]);
    tokio::try_join!(gateway, service, routes, nodes)
}

pub(super) async fn routes(
    app: &App,
    leases: &HashMap<Uuid, ActiveLease>,
    observed_at: u64,
) -> Result<Vec<HttpLoadBalancer>> {
    let Some(config) = &app.config.project_gateway else {
        return Ok(Vec::new());
    };
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .context("project Gateway cluster is unavailable")?;
    let (resources, slices) = tokio::join!(
        gateway_resources(app, config),
        config.get(
            cluster.kubectl_path(),
            &["-n", PROJECT_NAMESPACE, "endpointslices"]
        ),
    );
    let (gateway, service, routes, nodes) = resources?;
    let Some(port) = node_port(&gateway, &service) else {
        return Ok(Vec::new());
    };
    let jobs = task::spawn_blocking(worker_group::provisioned).await??;
    let boundary = observed_at / 5 * 5;
    let from = boundary.saturating_sub(5);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let candidates: Vec<_> = targets(&nodes, &jobs, leases, &cluster.node_pool, port)
        .into_iter()
        .filter(|(_, expiry)| *expiry > now)
        .take(vmotter_edge::MAX_BALANCER_TARGETS)
        .collect();
    let until = candidates
        .iter()
        .map(|(_, expiry)| *expiry)
        .fold(boundary.saturating_add(60), u64::min);
    let targets: Vec<_> = if until > now {
        candidates.into_iter().map(|(address, _)| address).collect()
    } else {
        Vec::new()
    };
    Ok(accepted_routes(&routes, &config.hostnames)
        .into_iter()
        .map(|(hostname, route)| {
            let targets = targets_for_route(route, slices.as_ref().ok(), &targets).to_vec();
            HttpLoadBalancer {
                validity: (!targets.is_empty()).then_some(RouteValidity { from, until }),
                resource_id: None,
                hostname: hostname.to_owned(),
                targets,
                public: true,
                private_hostname: None,
            }
        })
        .collect())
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
    ready_endpoints: Option<usize>,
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

fn endpoint_count(route: &Value, slices: &Value) -> usize {
    let services: BTreeSet<_> = items(&route["spec"]["rules"])
        .flat_map(|rule| items(&rule["backendRefs"]))
        .filter(|backend| {
            backend["namespace"]
                .as_str()
                .is_none_or(|name| name == PROJECT_NAMESPACE)
                && backend["group"].as_str().is_none_or(str::is_empty)
                && backend["kind"]
                    .as_str()
                    .is_none_or(|kind| kind == "Service")
                && backend["weight"].as_u64().unwrap_or(1) > 0
        })
        .filter_map(|backend| backend["name"].as_str())
        .collect();
    items(&slices["items"])
        .filter(|slice| {
            slice["metadata"]["namespace"] == PROJECT_NAMESPACE
                && slice["metadata"]["deletionTimestamp"].is_null()
                && slice["metadata"]["labels"]["kubernetes.io/service-name"]
                    .as_str()
                    .is_some_and(|service| services.contains(service))
        })
        .flat_map(|slice| items(&slice["endpoints"]))
        .filter(|endpoint| {
            endpoint["conditions"]["ready"] != false
                && endpoint["conditions"]["terminating"] != true
        })
        .flat_map(|endpoint| items(&endpoint["addresses"]))
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>()
        .len()
}

fn targets_for_route<'a>(
    route: &Value,
    slices: Option<&Value>,
    candidates: &'a [SocketAddrV4],
) -> &'a [SocketAddrV4] {
    if slices.is_some_and(|slices| endpoint_count(route, slices) > 0) {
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
    let slices = config.get(kubectl, &["-n", PROJECT_NAMESPACE, "endpointslices"]);
    let app_config = Arc::clone(&app.config);
    let inventory = task::spawn_blocking(move || -> Result<_> {
        let (generation, policy) = edge::policy()?;
        let leases = app_config
            .dns
            .as_ref()
            .context("guest DHCP unavailable")?
            .active_leases()?;
        Ok((generation, policy, leases, worker_group::provisioned()?))
    });
    let (descriptions, slices, inventory) = tokio::join!(descriptions, slices, inventory);
    let (gateway, service, routes, nodes) = descriptions.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Gateway status is temporarily unavailable.",
        )
    })?;
    let (generation, policy, leases, jobs) = inventory.map_err(internal)?.map_err(internal)?;
    let port = node_port(&gateway, &service);
    let observed_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(internal)?
        .as_secs();
    let sockets: Vec<_> = port
        .map(|port| targets(&nodes, &jobs, &leases, &cluster.node_pool, port))
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, expiry)| *expiry > observed_at)
        .take(vmotter_edge::MAX_BALANCER_TARGETS)
        .map(|(socket, _)| socket)
        .collect();
    let linked = app
        .cloudflare
        .as_ref()
        .map(|integration| integration.linked());
    let hosts = config
        .hostnames
        .iter()
        .map(|hostname| {
            let (route, route_state) = route_state(&routes, hostname);
            let manual_override = policy.has_http_hostname(hostname);
            let eligible_targets = route
                .filter(|_| matches!(route_state, RouteState::Accepted) && !manual_override)
                .map_or(&[][..], |route| {
                    targets_for_route(route, slices.as_ref().ok(), &sockets)
                });
            HostStatus {
                hostname: hostname.clone(),
                route: route
                    .and_then(|value| value["metadata"]["name"].as_str())
                    .map(str::to_owned),
                route_state,
                node_port_ready: port.is_some(),
                ready_endpoints: route
                    .zip(slices.as_ref().ok())
                    .map(|(route, slices)| endpoint_count(route, slices)),
                worker_targets: eligible_targets.len(),
                manual_override,
                edge: app.gateway_publication.edge_status(
                    generation,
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
    fn endpoint_count_deduplicates_and_ignores_unready_or_terminating_addresses() {
        let route = json!({"spec": {"rules": [{"backendRefs": [
            {"name": "web"}, {"name": "never", "weight": 0}, {"name": "outside", "namespace": "other"}
        ]}]}});
        let slice = |service: &str, endpoints: Value| {
            json!({
                "metadata": {"namespace": PROJECT_NAMESPACE, "labels": {"kubernetes.io/service-name": service}},
                "endpoints": endpoints,
            })
        };
        let slices = json!({"items": [
            slice("web", json!([
                {"addresses":["10.72.0.2"], "conditions":{"ready":true}},
                {"addresses":["10.72.0.2"], "conditions":{"ready":true}},
                {"addresses":["10.72.0.3"], "conditions":{"ready":false}},
                {"addresses":["10.72.0.4"], "conditions":{"ready":true,"terminating":true}}
            ])),
            slice("never", json!([{"addresses":["10.72.0.5"]}])),
            slice("outside", json!([{"addresses":["10.72.0.6"]}]))
        ]});
        assert_eq!(endpoint_count(&route, &slices), 1);
        let candidates = ["172.29.40.94:32526".parse().unwrap()];
        assert_eq!(
            targets_for_route(&route, Some(&slices), &candidates),
            candidates
        );
        assert!(targets_for_route(&route, None, &candidates).is_empty());
        assert!(targets_for_route(&route, Some(&json!({"items": []})), &candidates).is_empty());
    }
}
