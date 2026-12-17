use super::*;
use serde_json::json;
use std::net::Ipv4Addr;

pub(super) const CILIUM_NAMESPACE: &str = "kube-system";
pub(super) const GUARD: &str = "vmotter-infrastructure-guard";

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
                "direct-routing-device": "management0",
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

pub(super) fn workload_guard(namespace: &str, reserved: &[String]) -> Value {
    let private: std::collections::BTreeSet<_> = vmotter_edge::NON_INTERNET_IPV4
        .iter()
        .copied()
        .chain(reserved.iter().map(String::as_str))
        .chain(std::iter::once("::/0"))
        .collect();
    json!({
        "apiVersion": "cilium.io/v2",
        "kind": "CiliumNetworkPolicy",
        "metadata": {"namespace": namespace, "name": GUARD},
        "spec": {
            "endpointSelector": {},
            "enableDefaultDeny": {"ingress": false, "egress": false},
            "egressDeny": [
                {"toEntities": ["host", "remote-node", "kube-apiserver", "ingress"]},
                {"toCIDR": private},
                {"toEndpoints": [{"matchExpressions": [
                    {"key": "k8s:io.kubernetes.pod.namespace", "operator": "Exists"},
                    {"key": "k8s:io.kubernetes.pod.namespace", "operator": "NotIn",
                     "values": [namespace, "kube-system"]}
                ]}]}
            ]
        }
    })
}

fn matches_workload_guard(observed: &Value, reserved: &[String]) -> bool {
    let expected = workload_guard(PROJECT_NAMESPACE, reserved);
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

pub(super) async fn prefix(app: &App, subnet: Uuid, project: Option<&str>) -> Result<(Uuid, String, String)> {
    ensure!(
        super::managed_network::vks_worker(&app.config, subnet).is_some(),
        "the subnet is not configured for VKS data traffic"
    );
    let config = Arc::clone(&app.config);
    let project = project.map(str::to_owned);
    task::spawn_blocking(move || -> Result<_> {
        let row = crate::storage::connect()?
            .query_opt(
                "SELECT v.id,v.project_id,s.prefix::text FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
             WHERE s.id=$1 AND ($3::text IS NULL OR v.project_id=$3) AND s.vni IS NOT NULL AND NOT s.external_dhcp
               AND NOT EXISTS (
                 SELECT 1 FROM unnest($2::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix
               )",
                &[&subnet, &config.reserved_networks, &project],
            )?
            .context("the VKS subnet has no eligible IPv4 prefix")?;
        Ok((row.get(0),row.get(1),row.get(2)))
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

pub(super) async fn reserved_data_address(job: &Job, port: Uuid) -> Result<(Uuid, Uuid, Ipv4Addr)> {
    let job_id = job.id;
    task::spawn_blocking(move || -> Result<_> {
        let row = crate::storage::connect()?.query_opt(
            "SELECT v.id,p.subnet_id,host(p.address) FROM vmotter.network_ports p
             JOIN vmotter.jobs j ON j.network_port_id=p.id
             JOIN vmotter.worker_group g ON g.id=j.worker_group_id AND g.subnet_id=p.subnet_id
                  AND g.project_id=j.project_id AND g.subnet_worker=j.host
             JOIN vmotter.subnets s ON s.id=p.subnet_id JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
             JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.vm_id::text=j.result->>'id'
             JOIN vmotter.fleet_hosts h ON h.id=b.host_id AND h.worker_name=j.host
             WHERE p.id=$1 AND j.id=$2 AND j.deletion_state IS NULL
               AND NOT s.external_dhcp AND s.vni IS NOT NULL AND p.released_at IS NULL AND p.withdrawn_at IS NULL",
            &[&port,&job_id],
        )?.context("the managed VKS worker has no matching data NIC reservation")?;
        Ok((row.get(0), row.get(1), row.get::<_, String>(2).parse()?))
    }).await?
}

pub(super) async fn confirm_placement(
    app: &App, cluster: &worker_cluster::Cluster, job: &Job, vm: Uuid,
    member: &worker_cluster::Member, port: Uuid, allow_update: bool,
) -> Result<bool> {
    verify_management_address(app, job, vm, member).await?;
    let (vpc, subnet, _) = reserved_data_address(job, port).await?;
    let data_confirmed = allow_update && task::spawn_blocking(move || edge::managed_lease_confirmed(port)).await??;
    let placement = worker_cluster::Placement {
        project: &job.project_id,
        group: job.worker_group_id.as_deref().context("managed VKS worker group is missing")?,
        vpc,
        subnet,
    };
    cluster.confirm_placement(&job.name, vm, member, &placement, data_confirmed).await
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

fn uses_vpc_policy(config: &Config, project: &str, vpc: Uuid) -> bool {
    project != jobs::DEFAULT_PROJECT || super::project_gateway::vpc_hostname(config, vpc).is_some()
}

pub(super) async fn verify(app: &App, subnet: Uuid, project: Option<&str>) -> Result<()> {
    let (vpc, owner, prefix) = prefix(app, subnet, project).await?;
    let gateway = app.config.project_gateway.as_ref().context("Cilium observer is unavailable")?;
    let cluster = app.config.worker_cluster.as_ref().context("VKS cluster is unavailable")?;
    let workload = async {
        if uses_vpc_policy(&app.config, &owner, vpc) {
            ensure!(
                app.config.project_access.as_ref().is_some_and(|access| access.worker_vpcs.contains(&vpc)),
                "the VPC is not approved for independent VKS workers"
            );
            super::project_access::verify_vpc_policies(app, &owner, vpc).await?;
        } else {
            verify_workload_guard(app).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let args = ["-n", CILIUM_NAMESPACE, "ciliumnodeconfigs.v2.cilium.io"];
    let (live, ()) = tokio::try_join!(gateway.get(cluster.kubectl_path(), &args), workload)?;
    ensure!(
        verified_profile(&live, subnet, &prefix),
        "Cilium NodePort settings do not match the managed VKS data subnet"
    );
    Ok(())
}

async fn profile_scope(app: &App, subnet: Uuid) -> Result<(Uuid,String,String), ApiError> {
    prefix(app, subnet, None).await.map_err(|error| {
        eprintln!("VMOtter VKS subnet {subnet}: {error:#}");
        (
            StatusCode::CONFLICT,
            "Configure an eligible VKS data subnet before generating its Cilium profile.",
        )
    })
}

pub(super) async fn manifest(
    State(app): State<App>,
    Path(subnet): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (_, _, prefix) = profile_scope(&app, subnet).await?;
    Ok(Json(profile(subnet, &prefix)))
}

pub(super) async fn bundle(
    State(app): State<App>,
    Path(subnet): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (vpc, project, prefix) = profile_scope(&app, subnet).await?;
    let namespace = if uses_vpc_policy(&app.config, &project, vpc) {
        super::vks_project_policy::namespace(vpc)
    } else {
        PROJECT_NAMESPACE.to_owned()
    };
    Ok(Json(json!({
        "apiVersion": "v1", "kind": "List",
        "items": [profile(subnet, &prefix), workload_guard(&namespace, &app.config.reserved_networks)]
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedicated_gateway_uses_vpc_policy_for_the_default_project() {
        let dedicated = Uuid::new_v4();
        let shared = Uuid::new_v4();
        let config: Config = serde_json::from_value(json!({
            "workers":{},
            "project_gateway":{
                "reader_kubeconfig":"/etc/vmotter/gateway-reader.conf",
                "hostnames":["shared.example.net"],
                "vpcs":{(dedicated.to_string()):"dedicated.example.net"}
            }
        })).unwrap();
        assert!(uses_vpc_policy(&config, jobs::DEFAULT_PROJECT, dedicated));
        assert!(!uses_vpc_policy(&config, jobs::DEFAULT_PROJECT, shared));
        assert!(uses_vpc_policy(&config, "project-a", shared));
    }

    #[test]
    fn cilium_profile_only_matches_its_subnet_and_limits_nodeport_settings() {
        let id = Uuid::new_v4();
        let prefix = "172.30.4.0/24";
        let expected = profile(id, prefix);
        assert!(matches_profile(&expected, id, prefix));
        assert!(!matches_profile(&expected, Uuid::new_v4(), prefix));
        assert!(!matches_profile(&expected, id, "172.30.0.0/16"));
        for key in ["nodeport-addresses", "devices", "direct-routing-device", "bpf-lb-sock-hostns-only"] {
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
        let guard = workload_guard(PROJECT_NAMESPACE, &reserved);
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
