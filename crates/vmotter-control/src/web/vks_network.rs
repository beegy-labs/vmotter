use super::*;
use serde_json::json;

pub(super) const CILIUM_NAMESPACE: &str = "kube-system";
const GUARD: &str = "vmotter-infrastructure-guard";

fn profile_name(subnet: Uuid) -> String {
    format!("vmotter-vks-{subnet}")
}

fn profile(subnet: Uuid, prefix: &str) -> Value {
    json!({
        "apiVersion": "cilium.io/v2",
        "kind": "CiliumNodeConfig",
        "metadata": { "namespace": CILIUM_NAMESPACE, "name": profile_name(subnet) },
        "spec": {
            "nodeSelector": { "matchLabels": { (worker_cluster::DATA_SUBNET_LABEL): subnet } },
            "defaults": {
                "devices": "management0 data0",
                "force-device-detection": "false",
                "nodeport-addresses": prefix,
                "node-port-bind-protection": "true",
                "node-port-range": "30000,32767",
                "bpf-lb-sock-hostns-only": "true",
                "enable-ipv4-masquerade": "true",
                "enable-bpf-masquerade": "true",
                "enable-policy": "default"
            }
        }
    })
}

fn workload_guard(reserved: &[String]) -> Value {
    let private: std::collections::BTreeSet<_> = vmotter_edge::NON_INTERNET_IPV4
        .iter()
        .copied()
        .chain(reserved.iter().map(String::as_str))
        .chain(std::iter::once("::/0"))
        .collect();
    json!({
        "apiVersion": "cilium.io/v2",
        "kind": "CiliumNetworkPolicy",
        "metadata": {"namespace": PROJECT_NAMESPACE, "name": GUARD},
        "spec": {
            "endpointSelector": {},
            "enableDefaultDeny": {"ingress": false, "egress": false},
            "egressDeny": [
                {"toEntities": ["host", "remote-node", "kube-apiserver", "ingress"]},
                {"toCIDR": private},
                {"toEndpoints": [{"matchExpressions": [
                    {"key": "k8s:io.kubernetes.pod.namespace", "operator": "Exists"},
                    {"key": "k8s:io.kubernetes.pod.namespace", "operator": "NotIn",
                     "values": [PROJECT_NAMESPACE, "kube-system"]}
                ]}]}
            ]
        }
    })
}

fn matches_workload_guard(observed: &Value, reserved: &[String]) -> bool {
    let expected = workload_guard(reserved);
    observed["apiVersion"] == expected["apiVersion"]
        && observed["kind"] == expected["kind"]
        && observed["metadata"]["name"] == expected["metadata"]["name"]
        && observed["metadata"]["namespace"] == expected["metadata"]["namespace"]
        && observed["metadata"]["deletionTimestamp"].is_null()
        && observed["specs"].is_null()
        && observed["spec"] == expected["spec"]
}

fn matches_profile(observed: &Value, subnet: Uuid, prefix: &str) -> bool {
    let expected = profile(subnet, prefix);
    observed["apiVersion"] == expected["apiVersion"]
        && observed["kind"] == expected["kind"]
        && observed["metadata"]["name"] == expected["metadata"]["name"]
        && observed["metadata"]["namespace"] == expected["metadata"]["namespace"]
        && observed["metadata"]["deletionTimestamp"].is_null()
        && observed["spec"]["nodeSelector"] == expected["spec"]["nodeSelector"]
        && expected["spec"]["defaults"]
            .as_object()
            .is_some_and(|defaults| {
                defaults
                    .iter()
                    .all(|(key, value)| observed["spec"]["defaults"][key] == *value)
            })
}

fn overrides_profile(candidate: &Value, subnet: Uuid, expected: &Value) -> bool {
    let selector = &candidate["spec"]["nodeSelector"];
    if selector.is_null() || candidate["metadata"]["name"] == expected["metadata"]["name"] {
        return false;
    }
    let label = worker_cluster::DATA_SUBNET_LABEL;
    let subnet = subnet.to_string();
    if selector["matchLabels"][label]
        .as_str()
        .is_some_and(|value| value != subnet)
    {
        return false;
    }
    // Other node labels may be assigned by the scheduler or operator later.
    // Only disjointness on the reserved subnet label proves an override cannot apply.
    if selector["matchExpressions"]
        .as_array()
        .is_some_and(|expressions| {
            expressions.iter().any(|expression| {
                if expression["key"] != label {
                    return false;
                }
                let contains_subnet = expression["values"]
                    .as_array()
                    .is_some_and(|values| values.iter().any(|value| value == &subnet));
                match expression["operator"].as_str() {
                    Some("In") => !contains_subnet,
                    Some("NotIn") => contains_subnet,
                    Some("DoesNotExist") => true,
                    _ => false,
                }
            })
        })
    {
        return false;
    }
    expected["spec"]["defaults"]
        .as_object()
        .is_some_and(|defaults| {
            defaults
                .keys()
                .any(|key| candidate["spec"]["defaults"].get(key).is_some())
        })
}

fn verified_profile(list: &Value, subnet: Uuid, prefix: &str) -> bool {
    let expected = profile(subnet, prefix);
    list["items"].as_array().is_some_and(|configs| {
        configs
            .iter()
            .any(|config| matches_profile(config, subnet, prefix))
            && !configs
                .iter()
                .any(|config| overrides_profile(config, subnet, &expected))
    })
}

async fn prefix(app: &App, subnet: Uuid) -> Result<String> {
    ensure!(
        super::managed_network::vks_worker(&app.config, subnet).is_some(),
        "the subnet is not configured for VKS data traffic"
    );
    let config = Arc::clone(&app.config);
    task::spawn_blocking(move || -> Result<String> {
        let row = crate::storage::connect()?
            .query_opt(
                "SELECT s.prefix::text FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
             WHERE s.id=$1 AND v.project_id='default' AND s.vni IS NOT NULL AND NOT s.external_dhcp
               AND NOT EXISTS (
                 SELECT 1 FROM unnest($2::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix
               )",
                &[&subnet, &config.reserved_networks],
            )?
            .context("the VKS subnet has no eligible IPv4 prefix")?;
        Ok(row.get(0))
    })
    .await?
}

pub(super) async fn verify_management_address(
    app: &App,
    job: &Job,
    vm: Uuid,
    member: &worker_cluster::Member,
) -> Result<()> {
    let mac = job.result.as_ref()
        .and_then(|result| result["management_mac"].as_str())
        .context("managed VKS worker has no management NIC identity")?
        .to_owned();
    let leases = app.config.vks_management_leases.clone()
        .context("VKS management DHCP leases are not configured")?;
    let address = task::spawn_blocking(move || crate::dns::reserved_address(&leases, vm, &mac))
        .await??
        .context("waiting for the worker management DHCP lease")?;
    ensure!(
        member.internal_ipv4 == Some(address),
        "Kubernetes InternalIP differs from the worker management DHCP lease"
    );
    Ok(())
}

pub(super) async fn verify_workload_guard(app: &App) -> Result<()> {
    let gateway = app
        .config
        .project_gateway
        .as_ref()
        .context("VKS Gateway is not configured")?;
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .context("VKS cluster is unavailable")?;
    let args = [
        "-n",
        PROJECT_NAMESPACE,
        "ciliumnetworkpolicies.v2.cilium.io",
        GUARD,
    ];
    let guard = gateway.get(cluster.kubectl_path(), &args).await?;
    ensure!(
        matches_workload_guard(&guard, &app.config.reserved_networks),
        "the project Cilium workload guard does not cover the reserved networks"
    );
    Ok(())
}

pub(super) async fn verify(app: &App, subnet: Uuid) -> Result<()> {
    let gateway = app
        .config
        .project_gateway
        .as_ref()
        .context("VKS Gateway is not configured")?;
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .context("VKS cluster is unavailable")?;
    let args = ["-n", CILIUM_NAMESPACE, "ciliumnodeconfigs.v2.cilium.io"];
    let (prefix, live, ()) = tokio::try_join!(
        prefix(app, subnet),
        gateway.get(cluster.kubectl_path(), &args),
        verify_workload_guard(app),
    )?;
    ensure!(
        verified_profile(&live, subnet, &prefix),
        "Cilium NodePort settings do not match the managed VKS data subnet"
    );
    Ok(())
}

pub(super) async fn manifest(
    State(app): State<App>,
    Path(subnet): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let prefix = prefix(&app, subnet).await.map_err(|error| {
        eprintln!("VMOtter VKS subnet {subnet}: {error:#}");
        (
            StatusCode::CONFLICT,
            "Configure an eligible VKS data subnet before generating its Cilium profile.",
        )
    })?;
    Ok(Json(profile(subnet, &prefix)))
}

pub(super) async fn bundle(
    State(app): State<App>,
    Path(subnet): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let Json(node_profile) = manifest(State(app.clone()), Path(subnet)).await?;
    Ok(Json(json!({
        "apiVersion": "v1", "kind": "List",
        "items": [node_profile, workload_guard(&app.config.reserved_networks)]
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cilium_profile_only_matches_its_subnet_and_limits_nodeport_settings() {
        let id = Uuid::new_v4();
        let prefix = "172.30.4.0/24";
        let expected = profile(id, prefix);
        assert!(matches_profile(&expected, id, prefix));
        assert!(!matches_profile(&expected, Uuid::new_v4(), prefix));
        assert!(!matches_profile(&expected, id, "172.30.0.0/16"));
        for key in ["nodeport-addresses", "devices", "bpf-lb-sock-hostns-only"] {
            let mut bad = expected.clone();
            bad["spec"]["defaults"][key] = json!("0.0.0.0/0");
            assert!(!matches_profile(&bad, id, prefix));
        }
        let mut broad = expected.clone();
        broad["spec"]["nodeSelector"] = json!({});
        assert!(!matches_profile(&broad, id, prefix));
        assert!(verified_profile(
            &json!({"items": [expected.clone()]}),
            id,
            prefix
        ));
        broad["metadata"]["name"] = json!("overlapping");
        assert!(!verified_profile(
            &json!({"items": [expected.clone(), broad.clone()]}),
            id,
            prefix
        ));
        broad["spec"]["nodeSelector"]["matchLabels"][worker_cluster::DATA_SUBNET_LABEL] =
            json!(Uuid::new_v4());
        assert!(verified_profile(
            &json!({"items": [expected, broad]}),
            id,
            prefix
        ));
    }

    #[test]
    fn workload_guard_pins_public_management_ranges_and_preserves_project_dns_policy() {
        let reserved = vec!["198.51.100.60/32".to_owned()];
        let guard = workload_guard(&reserved);
        assert!(matches_workload_guard(&guard, &reserved));
        assert!(
            guard["spec"]["egressDeny"][1]["toCIDR"]
                .as_array()
                .unwrap()
                .contains(&json!("198.51.100.60/32"))
        );
        assert_eq!(guard["spec"]["enableDefaultDeny"]["egress"], false);
        assert!(!matches_workload_guard(&guard, &["198.51.100.0/24".into()]));
        let mut altered = guard;
        altered["spec"]["egressDeny"][0]["toEntities"] = json!(["host"]);
        assert!(!matches_workload_guard(&altered, &reserved));
    }
}
