use super::{GATEWAY_CLASS, GATEWAY_NAMESPACE, GATEWAY_READER, LISTENER};
use crate::web::{Config, vks_project_policy};
use serde_json::{Value, json};
use uuid::Uuid;

pub(in crate::web) fn vpc_gateway_name(vpc: Uuid) -> String {
    format!("vpc-{}", vpc.simple())
}

pub(in crate::web) fn vpc_hostname(config: &Config, vpc: Uuid) -> Option<&str> {
    config
        .project_gateway
        .as_ref()?
        .vpcs
        .get(&vpc)
        .map(String::as_str)
}

pub(in crate::web) fn extend_vpc_bundle(bundle: &mut Value, vpc: Uuid, hostname: &str) {
    let items = bundle["items"]
        .as_array_mut()
        .expect("VPC bundle items are an array");
    items.push(vpc_gateway_manifest(vpc, hostname));
    items.extend(vpc_reader_manifests(vpc));
}

fn vpc_gateway_manifest(vpc: Uuid, hostname: &str) -> Value {
    let name = vpc_gateway_name(vpc);
    let namespace = vks_project_policy::namespace(vpc);
    serde_json::json!({
        "apiVersion":"gateway.networking.k8s.io/v1","kind":"Gateway",
        "metadata":{"name":name,"namespace":GATEWAY_NAMESPACE},
        "spec":{"gatewayClassName":GATEWAY_CLASS,"listeners":[{
            "name":LISTENER,"protocol":"HTTP","port":80,"hostname":hostname,
            "allowedRoutes":{"namespaces":{"from":"Selector","selector":{
                "matchLabels":{"kubernetes.io/metadata.name":namespace}}},
                "kinds":[{"group":"gateway.networking.k8s.io","kind":"HTTPRoute"}]}
        }]}
    })
}

pub(super) fn vpc_reader_manifests(vpc: Uuid) -> [Value; 4] {
    let name = vpc_gateway_name(vpc);
    let gateway = format!("vmotter-reader-{name}");
    let namespace = vks_project_policy::namespace(vpc);
    let routes = "vmotter-edge-route-reader";
    let role = |namespace: &str, name: &str, rules: Value| {
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role",
            "metadata":{"namespace":namespace,"name":name},"rules":rules
        })
    };
    let binding = |namespace: &str, name: &str| {
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding",
            "metadata":{"namespace":namespace,"name":name},
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":name},
            "subjects":[{"apiGroup":"rbac.authorization.k8s.io","kind":"User","name":GATEWAY_READER}]
        })
    };
    [
        role(
            GATEWAY_NAMESPACE,
            &gateway,
            json!([
                {"apiGroups":["gateway.networking.k8s.io"],"resources":["gateways"],"resourceNames":[name],"verbs":["get"]},
                {"apiGroups":[""],"resources":["services"],"resourceNames":[format!("cilium-gateway-{name}")],"verbs":["get"]}
            ]),
        ),
        binding(GATEWAY_NAMESPACE, &gateway),
        role(
            &namespace,
            routes,
            json!([
                {"apiGroups":["gateway.networking.k8s.io"],"resources":["httproutes"],"verbs":["list"]},
                {"apiGroups":[""],"resources":["services"],"verbs":["list"]},
                {"apiGroups":["discovery.k8s.io"],"resources":["endpointslices"],"verbs":["list"]}
            ]),
        ),
        binding(&namespace, routes),
    ]
}

pub(in crate::web) fn vpc_route_constraints(vpc: Uuid, hostname: &str) -> Value {
    let name = vpc_gateway_name(vpc);
    json!({"validations":[
        {"expression":format!("has(object.spec.hostnames) && object.spec.hostnames == ['{hostname}']"),
         "message":"Use the assigned public hostname."},
        {"expression":format!("has(object.spec.parentRefs) && size(object.spec.parentRefs) == 1 &&
            object.spec.parentRefs.all(p, p.group == 'gateway.networking.k8s.io' && p.kind == 'Gateway'
             && has(p.namespace) && p.namespace == '{GATEWAY_NAMESPACE}' && p.name == '{name}'
             && has(p.sectionName) && p.sectionName == '{LISTENER}' && !has(p.port))"),
         "message":"Use the assigned VPC Gateway listener."},
        {"expression":"has(object.spec.rules) && size(object.spec.rules) == 1 &&
            object.spec.rules.all(r, (!has(r.filters) || size(r.filters) == 0) &&
              has(r.backendRefs) && size(r.backendRefs) == 1 &&
              r.backendRefs.all(b, (!has(b.namespace) || b.namespace == request.namespace) &&
                b.group == '' && b.kind == 'Service' && has(b.port) &&
                (!has(b.weight) || b.weight > 0) && (!has(b.filters) || size(b.filters) == 0)))",
         "message":"Select one Service and port in this VPC namespace."}
    ]})
}
