use super::*;
use serde_json::json;

pub(super) const DEPLOYER: &str = "vmotter-deployer";
const ISSUER: &str = "vmotter-project-token-issuer";
pub(super) const ELIGIBLE_VPC: &str = "EXISTS (
    SELECT 1 FROM vmotter.subnets s WHERE s.vpc_id=v.id AND s.id=ANY($2)
    AND NOT s.external_dhcp AND s.vni IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM unnest($3::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)
)";

pub(super) fn eligible_subnets(config: &Config) -> Vec<Uuid> {
    config
        .managed_subnets
        .keys()
        .copied()
        .filter(|subnet| super::managed_network::vks_worker(config, *subnet).is_some())
        .collect()
}

pub(super) struct Vpc {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) project: String,
}

pub(super) async fn eligible_vpcs(
    config: &std::sync::Arc<Config>,
    project: Option<String>,
    vpc: Option<Uuid>,
) -> Result<Vec<Vpc>, ApiError> {
    let config = config.clone();
    task::spawn_blocking(move || -> Result<_> {
        let rows = crate::storage::connect()?.query(
            &format!(
                "SELECT v.id,v.name,v.project_id FROM vmotter.vpcs v
             WHERE ($1::text IS NULL OR v.project_id=$1) AND ($4::uuid IS NULL OR v.id=$4)
               AND {ELIGIBLE_VPC} ORDER BY v.name,v.id"
            ),
            &[
                &project,
                &eligible_subnets(&config),
                &config.reserved_networks,
                &vpc,
            ],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let project = row.get::<_, String>(2);
                crate::identity::project_accounts::valid_slug(&project).then(|| Vpc {
                    id: row.get(0),
                    name: row.get(1),
                    project,
                })
            })
            .collect())
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

pub(super) fn namespace(vpc: Uuid) -> String {
    format!("vmotter-project-{vpc}")
}

fn admission(
    name: &str,
    namespace: &str,
    resources: &[(&str, &str)],
    mut spec: Value,
) -> [Value; 2] {
    let rule = |group, resource| json!({"apiGroups":[group],"apiVersions":["v1"],"operations":["CREATE","UPDATE"],"resources":[resource],"scope":"Namespaced"});
    let rules: Vec<_> = resources
        .iter()
        .map(|&(group, resource)| rule(group, resource))
        .collect();
    spec["failurePolicy"] = json!("Fail");
    spec["matchConstraints"] = json!({"matchPolicy":"Equivalent","resourceRules":rules,
        "namespaceSelector":{},"objectSelector":{}});
    [
        json!({"apiVersion":"admissionregistration.k8s.io/v1","kind":"ValidatingAdmissionPolicy",
               "metadata":{"name":name},"spec":spec}),
        json!({"apiVersion":"admissionregistration.k8s.io/v1","kind":"ValidatingAdmissionPolicyBinding",
               "metadata":{"name":name},"spec":{"policyName":name,"validationActions":["Deny"],
               "matchResources":{"matchPolicy":"Equivalent","objectSelector":{},"namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":namespace}}}}}),
    ]
}

pub(super) fn manifests(project: &str, vpc: Uuid, reserved: &[String], hostname: Option<&str>) -> Value {
    let ns = namespace(vpc);
    let mut policies = vec![
        format!("{ns}-pods"),
        format!("{ns}-deploy"),
        format!("{ns}-services"),
    ];
    let route_policy = format!("{ns}-routes");
    if hostname.is_some() {
        policies.push(route_policy.clone());
    }
    let observer = format!("{ns}-verify");
    let object = |api, kind, name| json!({"apiVersion":api,"kind":kind,"metadata":{"namespace":ns,"name":name}});
    let mut items = vec![json!({"apiVersion":"v1","kind":"Namespace","metadata":{
        "name":ns,"labels":{"vmotter.io/project":project,"vmotter.io/vpc":vpc,
        "pod-security.kubernetes.io/enforce":"restricted","pod-security.kubernetes.io/enforce-version":"latest"}}})];
    for name in ["default", DEPLOYER] {
        let mut account = object("v1", "ServiceAccount", name);
        account["automountServiceAccountToken"] = json!(false);
        items.push(account);
    }

    let read = ["get", "list", "watch"];
    let write = [
        "get", "list", "watch", "create", "update", "patch", "delete",
    ];
    let mut role = object("rbac.authorization.k8s.io/v1", "Role", DEPLOYER);
    role["rules"] = json!([
        {"apiGroups":["apps"],"resources":["deployments","deployments/scale"],"verbs":write},
        {"apiGroups":["apps"],"resources":["replicasets"],"verbs":read},
        {"apiGroups":[""],"resources":["configmaps","services"],"verbs":write},
        {"apiGroups":[""],"resources":["pods","pods/log","events"],"verbs":read},
        {"apiGroups":["discovery.k8s.io"],"resources":["endpointslices"],"verbs":read}
    ]);
    if hostname.is_some() {
        role["rules"].as_array_mut().expect("deployer rules are an array").push(
            json!({"apiGroups":["gateway.networking.k8s.io"],"resources":["httproutes"],"verbs":write})
        );
    }
    items.push(role);
    let mut issuer = object("rbac.authorization.k8s.io/v1", "Role", ISSUER);
    issuer["rules"] = json!([
        {"apiGroups":[""],"resources":["serviceaccounts/token"],"resourceNames":[DEPLOYER],"verbs":["create"]},
        {"apiGroups":[""],"resources":["serviceaccounts"],"resourceNames":["default",DEPLOYER],"verbs":["get"]},
        {"apiGroups":["rbac.authorization.k8s.io"],"resources":["roles","rolebindings"],"resourceNames":[DEPLOYER,ISSUER],"verbs":["get"]},
        {"apiGroups":[""],"resources":["resourcequotas"],"resourceNames":["project-budget"],"verbs":["get"]},
        {"apiGroups":[""],"resources":["limitranges"],"resourceNames":["container-defaults"],"verbs":["get"]},
        {"apiGroups":["networking.k8s.io"],"resources":["networkpolicies"],"resourceNames":["project-network"],"verbs":["get"]},
        {"apiGroups":["cilium.io"],"resources":["ciliumnetworkpolicies"],"resourceNames":[super::vks_network::GUARD],"verbs":["get"]}
    ]);
    if hostname.is_some() {
        issuer["rules"].as_array_mut().expect("issuer rules are an array").push(
            json!({"apiGroups":["cilium.io"],"resources":["ciliumnetworkpolicies"],
                "resourceNames":["gateway-ingress"],"verbs":["get"]})
        );
    }
    items.push(issuer);
    for (name, subject) in [
        (
            DEPLOYER,
            json!({"kind":"ServiceAccount","name":DEPLOYER,"namespace":ns}),
        ),
        (
            ISSUER,
            json!({"apiGroup":"rbac.authorization.k8s.io","kind":"User","name":ISSUER}),
        ),
    ] {
        let mut binding = object("rbac.authorization.k8s.io/v1", "RoleBinding", name);
        binding["roleRef"] =
            json!({"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":name});
        binding["subjects"] = json!([subject]);
        items.push(binding);
    }
    items.extend([
        json!({"apiVersion":"rbac.authorization.k8s.io/v1","kind":"ClusterRole","metadata":{"name":observer},"rules":[
            {"apiGroups":[""],"resources":["namespaces"],"resourceNames":[ns],"verbs":["get"]},
            {"apiGroups":["admissionregistration.k8s.io"],"resources":["validatingadmissionpolicies","validatingadmissionpolicybindings"],
             "resourceNames":policies,"verbs":["get"]},
            {"apiGroups":["rbac.authorization.k8s.io"],"resources":["clusterroles","clusterrolebindings"],"resourceNames":[observer],"verbs":["get"]}
        ]}),
        json!({"apiVersion":"rbac.authorization.k8s.io/v1","kind":"ClusterRoleBinding","metadata":{"name":observer},
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"ClusterRole","name":observer},
            "subjects":[{"apiGroup":"rbac.authorization.k8s.io","kind":"User","name":ISSUER}]})
    ]);

    let mut quota = object("v1", "ResourceQuota", "project-budget");
    quota["spec"]["hard"] = json!({"requests.cpu":"4","requests.memory":"8Gi",
        "limits.cpu":"6","limits.memory":"10Gi","pods":"12","count/deployments.apps":"6",
        "services":"8","services.nodeports":"0","services.loadbalancers":"0"});
    items.push(quota);
    let mut limits = object("v1", "LimitRange", "container-defaults");
    limits["spec"]["limits"] = json!([{"type":"Container","defaultRequest":{"cpu":"100m","memory":"128Mi"},
        "default":{"cpu":"500m","memory":"512Mi"}}]);
    items.push(limits);

    let placement = format!(
        "has(variables.pod.nodeSelector) && '{project_label}' in variables.pod.nodeSelector && \
         variables.pod.nodeSelector['{project_label}'] == '{project}' && \
         '{vpc_label}' in variables.pod.nodeSelector && variables.pod.nodeSelector['{vpc_label}'] == '{vpc}' && \
         ((request.resource.resource == 'pods' && request.operation != 'CREATE') || !has(variables.pod.nodeName) || variables.pod.nodeName == '') && \
         (!has(variables.pod.schedulerName) || variables.pod.schedulerName == 'default-scheduler') && \
         (!has(variables.pod.serviceAccountName) || variables.pod.serviceAccountName in ['', 'default']) && \
         (!has(variables.pod.automountServiceAccountToken) || !variables.pod.automountServiceAccountToken)",
        project_label = worker_cluster::PLACEMENT_PROJECT_LABEL,
        vpc_label = worker_cluster::PLACEMENT_VPC_LABEL,
    );
    for (name, resources, pod) in [
        (&policies[0], [("", "pods")], "object.spec"),
        (
            &policies[1],
            [("apps", "deployments")],
            "object.spec.template.spec",
        ),
    ] {
        items.extend(admission(name, &ns, &resources, json!({
            "variables":[{"name":"pod","expression":pod}],
            "validations":[{"expression":placement,"message":"Use the project and VPC placement labels and the default workload account."}]
        })));
    }
    items.extend(admission(&policies[2], &ns, &[("", "services")], json!({"validations":[{
        "expression":"object.spec.type == 'ClusterIP' && (!has(object.spec.externalIPs) || size(object.spec.externalIPs) == 0)",
        "message":"Use a ClusterIP service without external addresses."}]})));
    let mut network = object("networking.k8s.io/v1", "NetworkPolicy", "project-network");
    network["spec"] = json!({"podSelector":{},"policyTypes":["Ingress","Egress"],
        "ingress":[{"from":[{"podSelector":{}}]}],
        "egress":[{"to":[{"podSelector":{}}]},
            {"to":[{"namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"kube-system"}},
                "podSelector":{"matchLabels":{"k8s-app":"kube-dns"}}}],
             "ports":[{"port":53,"protocol":"UDP"},{"port":53,"protocol":"TCP"}]}]});
    items.extend([network, super::vks_network::workload_guard(&ns, reserved)]);
    if let Some(hostname) = hostname {
        items.extend(admission(&route_policy, &ns, &[("gateway.networking.k8s.io", "httproutes")],
            super::project_gateway::vpc_route_constraints(vpc, hostname)));
        let mut ingress = object("cilium.io/v2", "CiliumNetworkPolicy", "gateway-ingress");
        ingress["spec"] = json!({"endpointSelector":{"matchLabels":{"vmotter.io/gateway-backend":"true"}},
            "ingress":[{"fromEntities":["ingress"],"toPorts":[{"ports":[{"port":"8080","protocol":"TCP"}]}]}]});
        items.push(ingress);
    }
    json!({"apiVersion":"v1","kind":"List","items":items})
}

pub(super) fn verified_account(expected: &Value, live: &Value) -> Result<String> {
    let requirements = expected["items"]
        .as_array()
        .context("invalid VKS policy bundle")?;
    let objects = live["items"]
        .as_array()
        .context("invalid Kubernetes policy list")?;
    let mut deployer = None;
    for required in requirements {
        let name = required["metadata"]["name"]
            .as_str()
            .context("VKS policy has no name")?;
        let kind = required["kind"]
            .as_str()
            .context("VKS policy has no kind")?;
        let mut candidates = objects.iter().filter(|object| {
            object["kind"] == kind
                && object["apiVersion"] == required["apiVersion"]
                && object["metadata"]["name"] == name
                && object["metadata"]["namespace"] == required["metadata"]["namespace"]
        });
        let current = candidates
            .next()
            .with_context(|| format!("missing {kind} {name}"))?;
        ensure!(
            candidates.next().is_none() && current["metadata"]["deletionTimestamp"].is_null(),
            "{kind} {name} is ambiguous or being deleted"
        );
        let uid = current["metadata"]["uid"]
            .as_str()
            .context("Kubernetes policy identity is unavailable")?;
        ensure!(
            uid.parse::<Uuid>().is_ok(),
            "invalid Kubernetes resource identity"
        );
        let matches = match kind {
            "Namespace" => {
                current["status"]["phase"] == "Active"
                    && required["metadata"]["labels"]
                        .as_object()
                        .is_some_and(|labels| {
                            labels
                                .iter()
                                .all(|(key, value)| current["metadata"]["labels"][key] == *value)
                        })
            }
            "ServiceAccount" => current["automountServiceAccountToken"] == false,
            "Role" | "ClusterRole" => {
                current["rules"] == required["rules"] && current["aggregationRule"].is_null()
            }
            "RoleBinding" | "ClusterRoleBinding" => {
                current["roleRef"] == required["roleRef"]
                    && current["subjects"] == required["subjects"]
            }
            "ValidatingAdmissionPolicy" => {
                current["spec"] == required["spec"]
                    && current["status"]["typeChecking"]["expressionWarnings"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
            }
            _ => current["spec"] == required["spec"],
        };
        ensure!(
            matches,
            "{kind} {name} differs from the required VKS policy"
        );
        if kind == "ServiceAccount" && name == DEPLOYER {
            deployer = Some(uid.to_owned());
        }
    }
    deployer.context("the project deployer service account was not observed")
}

pub(super) async fn bundle(
    State(app): State<App>,
    Path(vpc): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let vpc = eligible_vpcs(&app.config, None, Some(vpc))
        .await?
        .into_iter()
        .next()
        .ok_or((
            StatusCode::CONFLICT,
            "Configure an eligible VKS data subnet in this VPC.",
        ))?;
    let hostname = super::project_gateway::vpc_hostname(&app.config, vpc.id);
    let mut bundle = manifests(&vpc.project, vpc.id, &app.config.reserved_networks, hostname);
    if let Some(hostname) = hostname {
        let (name, suffix) = (hostname.to_owned(), private_balancer_suffix(&app.config).map(str::to_owned));
        let zone = app.config.cloudflare_zone.clone();
        let in_use = task::spawn_blocking(move || -> Result<_> {
            let mut db = crate::storage::connect()?;
            let (_, desired) = edge::read_policy(&mut db)?;
            Ok(desired.has_http_hostname(&name)
                || suffix.as_deref().is_some_and(|suffix| desired.private_load_balancer_names(suffix)
                    .any(|hostname| hostname == name))
                || db.query(
                    "SELECT j.public_hostname,j.public_dns_label,r.name,j.ssh_tls_enabled
                     FROM vmotter.jobs j
                     LEFT JOIN vmotter.network_ports p ON p.id=j.network_port_id
                     LEFT JOIN vmotter.subnets s ON s.id=p.subnet_id
                     LEFT JOIN vmotter.network_regions r ON r.id=s.region_id
                     WHERE j.deletion_state IS DISTINCT FROM 'deleted'
                       AND (j.public_hostname=$1 OR (j.ssh_tls_enabled
                         AND j.public_dns_label=split_part($1,'.',1)))",
                    &[&name],
                )?.into_iter().any(|job| {
                    job.get::<_, Option<String>>(0).as_deref() == Some(&name)
                        || (job.get::<_, bool>(3) && super::public_ssh::hostname(
                            &job.get::<_, String>(1),
                            job.get::<_, Option<String>>(2).as_deref(),
                            zone.as_deref(),
                        ).as_deref() == Some(&name))
                }))
        }).await.map_err(internal)?.map_err(internal)?;
        if in_use {
            return Err((StatusCode::CONFLICT, "The VKS Gateway hostname is already assigned to a VM or load balancer."));
        }
        super::project_gateway::extend_vpc_bundle(&mut bundle, vpc.id, hostname);
    }
    if super::project_internet::vpc_enabled(&app, vpc.id) {
        super::project_internet::extend_vpc_bundle(&mut bundle, vpc.id);
    }
    Ok(Json(bundle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_verification_rejects_weakened_or_missing_policy() -> Result<()> {
        let expected = manifests("project-a", Uuid::new_v4(), &[], None);
        let mut live = expected.clone();
        let items = live["items"].as_array_mut().unwrap();
        let mut deployer = String::new();
        for item in items {
            let uid = Uuid::new_v4().to_string();
            item["metadata"]["uid"] = json!(uid);
            if item["kind"] == "Namespace" {
                item["status"]["phase"] = json!("Active");
            }
            if item["kind"] == "ServiceAccount" && item["metadata"]["name"] == DEPLOYER {
                deployer = uid;
            }
        }
        assert_eq!(verified_account(&expected, &live)?, deployer);
        for (kind, field, value) in [
            ("CiliumNetworkPolicy", "/spec/egressDeny", json!([])),
            ("RoleBinding", "/subjects", json!([])),
            (
                "ValidatingAdmissionPolicyBinding",
                "/spec/validationActions",
                json!(["Warn"]),
            ),
            (
                "NetworkPolicy",
                "/metadata/deletionTimestamp",
                json!("2026-01-01T00:00:00Z"),
            ),
        ] {
            let mut incorrect = live.clone();
            let item = incorrect["items"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|item| item["kind"] == kind)
                .unwrap();
            if kind == "NetworkPolicy" {
                item["metadata"]["deletionTimestamp"] = Value::Null;
            }
            *item
                .pointer_mut(field)
                .unwrap_or_else(|| panic!("{kind} field {field} is missing")) = value;
            assert!(verified_account(&expected, &incorrect).is_err());
        }
        live["items"]
            .as_array_mut()
            .unwrap()
            .retain(|item| item["kind"] != "ResourceQuota");
        assert!(verified_account(&expected, &live).is_err());
        Ok(())
    }
}
