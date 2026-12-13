// A read-only subset of the Kubernetes API. Never forward client paths or credentials.
use super::*;
use serde_json::json;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Grants(Mutex<BTreeMap<Uuid, Instant>>);

pub(super) async fn issue(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    let mut grants = app.worker_grants.0.lock().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Worker access unavailable.",
        )
    })?;
    let now = Instant::now();
    grants.retain(|_, expires| *expires > now);
    if grants.len() >= 1024 {
        return Err((StatusCode::TOO_MANY_REQUESTS, "Too many worker sessions."));
    }
    let id = Uuid::new_v4();
    grants.insert(id, now + Duration::from_secs(3600));
    Ok(Json(json!({"token":id,"expires_in":3600})))
}

pub(super) async fn read(
    State(app): State<App>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Value>), StatusCode> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if app
        .worker_grants
        .0
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .get(&token)
        .is_none_or(|expires| *expires <= Instant::now())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let result = match path.trim_end_matches('/') {
        "api" => json!({"kind":"APIVersions","versions":["v1"],"serverAddressByClientCIDRs":[]}),
        "apis" => json!({"kind":"APIGroupList","apiVersion":"v1","groups":[]}),
        "api/v1" => {
            json!({"kind":"APIResourceList","apiVersion":"v1","groupVersion":"v1","resources":[
          {"name":"nodes","singularName":"node","namespaced":false,"kind":"Node","verbs":["get","list"],"shortNames":["no"]}]})
        }
        "version" => {
            json!({"gitVersion":cluster.version().await.map_err(|_|StatusCode::BAD_GATEWAY)?.git_version})
        }
        p if p == "api/v1/nodes" || p.starts_with("api/v1/nodes/") => {
            let name = p.strip_prefix("api/v1/nodes/");
            let jobs = task::spawn_blocking(worker_group::provisioned)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let mut nodes = vec![];
            for job in jobs {
                if name.is_some_and(|n| n != job.name) {
                    continue;
                }
                let (Some(uid), Some(vm)) = (
                    job.worker_node_uid,
                    job.result.as_ref().and_then(|v| v["id"].as_str()),
                ) else {
                    continue;
                };
                if let Some(node) = cluster
                    .visible_worker(&job.name, &uid, vm)
                    .await
                    .map_err(|_| StatusCode::BAD_GATEWAY)?
                {
                    nodes.push(node);
                }
            }
            if name.is_some() && nodes.is_empty() {
                return Err(StatusCode::NOT_FOUND);
            }
            let table = headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("as=Table"));
            if table {
                worker_table(nodes)
            } else if name.is_some() {
                nodes.pop().ok_or(StatusCode::NOT_FOUND)?
            } else {
                json!({"kind":"NodeList","apiVersion":"v1","metadata":{},"items":nodes})
            }
        }
        _ => return Err(StatusCode::NOT_FOUND),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

fn worker_table(nodes: Vec<Value>) -> Value {
    let rows=nodes.into_iter().map(|node|{
        let ready=node["status"]["conditions"].as_array().and_then(|items|items.iter().find(|condition|condition["type"]=="Ready"));
        let mut state=match ready {
            Some(condition) if condition["status"]=="True"=>"Ready",
            Some(_)=>"NotReady",
            None=>"Unknown"
        }.to_owned();
        if node["spec"]["unschedulable"]==true {state.push_str(",SchedulingDisabled");}
        json!({"cells":[node["metadata"]["name"],state,node["metadata"]["labels"]["vmotter.io/worker-group"],node["status"]["nodeInfo"]["kubeletVersion"]],
        "object":{"kind":"PartialObjectMetadata","apiVersion":"meta.k8s.io/v1","metadata":node["metadata"]}})
    }).collect::<Vec<_>>();
    json!({"kind":"Table","apiVersion":"meta.k8s.io/v1","metadata":{},"columnDefinitions":[
      {"name":"Name","type":"string","format":"name"},
      {"name":"Status","type":"string"},
      {"name":"Worker group","type":"string"},
      {"name":"Version","type":"string"}
    ],"rows":rows})
}

#[test]
fn table_preserves_readiness_and_scheduling_state() {
    let node = json!({"metadata":{"name":"w-1","labels":{"vmotter.io/worker-group":"web"}},"spec":{"unschedulable":true},"status":{"conditions":[{"type":"Ready","status":"True"}],"nodeInfo":{"kubeletVersion":"v1.34.9"}}});
    assert_eq!(
        worker_table(vec![node])["rows"][0]["cells"],
        json!(["w-1", "Ready,SchedulingDisabled", "web", "v1.34.9"])
    );
}
