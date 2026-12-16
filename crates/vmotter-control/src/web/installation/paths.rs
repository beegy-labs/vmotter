use super::*;

#[derive(Deserialize)]
pub(in crate::web) struct FlowQuery {
    #[serde(flatten)]
    scope: Scope,
    kind: String,
    #[serde(default)]
    offset: usize,
    server_id: Option<Uuid>,
}

pub(in crate::web) async fn flows(
    State(app): State<App>,
    Query(input): Query<FlowQuery>,
) -> Result<([(&'static str, &'static str); 1], Json<Value>), ApiError> {
    input.scope.validate()?;
    if !["management", "ingress", "egress", "internal"].contains(&input.kind.as_str()) {
        return Err((StatusCode::BAD_REQUEST, "Invalid installation path."));
    }
    let result = tokio::task::spawn_blocking(move || read(&app, input))
        .await
        .map_err(super::super::internal)?
        .map_err(unavailable)?;
    Ok(([("cache-control", "no-store")], Json(result)))
}

fn endpoint(kind: &str, server: Option<&Value>, scope: &Scope, label: Option<&str>) -> Value {
    let outside = server.is_some_and(|server| !scope.includes(server));
    json!({"kind":kind, "server_id":server.filter(|_| !outside).map(|server| &server["id"]),
        "label":if outside { None } else { label.or_else(|| server.and_then(|server| server["name"].as_str())) },
        "outside_scope":outside})
}

fn read(app: &App, input: FlowQuery) -> anyhow::Result<Value> {
    let mut db = crate::storage::connect()?;
    let (_, servers) = inventory(&mut db)?;
    let now = crate::clock::epoch_seconds_or_zero();
    let evidence = evidence::read(&mut db, app).unwrap_or_default();
    let bound = |binding: Option<Binding>, role: &str| {
        binding.and_then(|binding| {
            let id = binding.server_id.to_string();
            servers
                .iter()
                .find(|server| server["id"] == id && has_role(server, role))
        })
    };
    let master = bound(app.installation_bindings.controller, "controller");
    let edge = bound(
        app.installation_bindings
            .edge
            .filter(|value| value.dedicated),
        "edge",
    );
    let states = app.fleet.host_states();
    let observation = |server: &Value, role: &str| {
        evidence.get(&(
            server["id"].as_str().unwrap_or_default().to_owned(),
            role.to_owned(),
        ))
    };
    let scope = &input.scope;
    let mut rows = Vec::new();
    let mut push = |id: String,
                    from: (&str, Option<&Value>),
                    to: (&str, Option<&Value>),
                    protocol: &str,
                    status: &str,
                    observed: Option<u64>,
                    label: Option<&str>| {
        let endpoints = [from, to];
        if (!scope.unscoped()
            && !endpoints
                .iter()
                .any(|(_, server)| server.is_some_and(|server| scope.includes(server))))
            || scope.role.as_deref().is_some_and(|role| {
                !endpoints.iter().any(|(kind, server)| {
                    *kind == role
                        || (role == "compute"
                            && matches!(*kind, "instance" | "bridge")
                            && server.is_some())
                })
            })
            || input.server_id.is_some_and(|id| {
                !endpoints.iter().any(|(_, server)| {
                    server.is_some_and(|server| {
                        scope.includes(server) && server["id"] == id.to_string()
                    })
                })
            })
        {
            return;
        }
        rows.push(json!({"id":id,"source":endpoint(from.0,from.1,scope,None),
            "target":endpoint(to.0,to.1,scope,label),"protocol":protocol,"evidence":status,
            "observed_at":observed,"reason":null,"metric":null}));
    };
    let mut coverage = "partial";
    let mut edge_bytes = None;
    match input.kind.as_str() {
        "management" => {
            if app.edge_token.is_some() {
                let observed = edge.and_then(|server| observation(server, "edge"));
                push(
                    "edge-report".to_owned(),
                    ("edge", edge),
                    ("controller", master),
                    "HTTP",
                    observed.map_or("configured", |obs| path_state(obs.state(now, "edge"))),
                    observed.and_then(|obs| obs.success),
                    None,
                );
            }
            for server in &servers {
                if let Some(name) = server["worker_name"]
                    .as_str()
                    .filter(|name| app.config.workers.contains_key(*name))
                {
                    let (state, at) = observation(server, "compute")
                        .map(|obs| (obs.state(now, "compute"), obs.success))
                        .or_else(|| {
                            app.installation_bindings
                                .compute
                                .get(name)
                                .is_none()
                                .then(|| states.get(name).copied())
                                .flatten()
                        })
                        .unwrap_or(("collecting", None));
                    push(
                        format!("ssh:{}", server["id"]),
                        ("controller", master),
                        ("compute", Some(server)),
                        "SSH",
                        path_state(state),
                        at,
                        None,
                    );
                }
            }
        }
        "ingress" => {
            let row = db.query_one("SELECT policy FROM vmotter.edge_policy WHERE id", &[])?;
            let policy: Value = row.get(0);
            let edge_state = edge.and_then(|server| observation(server, "edge"));
            let current = edge_state.filter(|obs| obs.state(now, "edge") == "current");
            let status = match current.and_then(|obs| obs.policy_state.as_deref()) {
                Some("applied") => "applied",
                Some("failed") => "failed",
                _ => "configured",
            };
            if policy["http"]
                .as_array()
                .is_some_and(|routes| !routes.is_empty())
                || policy["tcp"]
                    .as_array()
                    .is_some_and(|routes| !routes.is_empty())
                || policy["load_balancers"]
                    .as_array()
                    .is_some_and(|routes| routes.iter().any(|route| route["public"] != false))
            {
                push(
                    "external-edge".into(),
                    ("external", None),
                    ("edge", edge),
                    "HTTP / TCP",
                    status,
                    current.and_then(|obs| obs.success),
                    None,
                );
            }
            let targets = db.query("SELECT j.result->>'id',j.host FROM vmotter.jobs j
                 WHERE j.status='succeeded' AND j.deletion_state IS NULL AND j.result->>'id' IS NOT NULL", &[])?
                .into_iter().fold(BTreeMap::<String, Option<String>>::new(), |mut map, row| {
                    map.entry(row.get(0)).and_modify(|host| *host = None).or_insert_with(|| Some(row.get(1)));
                    map
                });
            for (group, protocol) in [("http", "HTTP"), ("tcp", "TCP"), ("load_balancers", "HTTP")]
            {
                for route in policy[group].as_array().into_iter().flatten() {
                    if group == "load_balancers" && route["public"] == false {
                        continue;
                    }
                    let routes: Vec<_> = if group == "load_balancers" {
                        route["targets"].as_array().into_iter().flatten().collect()
                    } else {
                        vec![route]
                    };
                    for target in routes {
                        let Some(vm) = target["vm"].as_str() else {
                            continue;
                        };
                        let host = targets.get(vm).and_then(|name| name.as_deref());
                        let server = host.and_then(|name| {
                            servers.iter().find(|server| server["worker_name"] == name)
                        });
                        let id = route["hostname"].as_str().unwrap_or_default();
                        let key = if group == "tcp" {
                            route["public"].to_string()
                        } else {
                            id.to_owned()
                        };
                        // Use the public listener only as opaque identity, never as a displayed address.
                        use std::hash::{Hash, Hasher};
                        let mut hash = std::collections::hash_map::DefaultHasher::new();
                        (group, key, vm).hash(&mut hash);
                        push(
                            format!("{group}:{:016x}", hash.finish()),
                            ("edge", edge),
                            ("instance", server),
                            protocol,
                            status,
                            current.and_then(|obs| obs.success),
                            None,
                        );
                    }
                }
            }
            if scope.unscoped() && input.server_id.is_none() && scope.role.is_none() {
                edge_bytes = super::super::edge::observed_edge_bytes(&mut db).ok().flatten()
                    .map(|value| json!({"scope":"edge_global","window_seconds":value["seconds"],
                        "rx_bytes":value["rx"],"tx_bytes":value["tx"],"observed_at":value["reported_at"]}));
            }
            coverage = "complete";
        }
        "egress" => {
            if let Some(settings) = super::super::guest_network::effective_settings(
                &mut db,
                app.config.guest_network.as_ref(),
            )? {
                push(
                    "guest-bridge".into(),
                    ("guest_network", None),
                    ("bridge", None),
                    "L2",
                    "configured",
                    None,
                    None,
                );
                push(
                    "bridge-gateway".into(),
                    ("bridge", None),
                    ("gateway", None),
                    "IP",
                    "configured",
                    None,
                    None,
                );
                if settings.manages_nat() {
                    push(
                        "gateway-egress".into(),
                        ("gateway", None),
                        ("external", None),
                        "NAT",
                        "configured",
                        None,
                        None,
                    );
                }
            } else {
                coverage = "unavailable";
            }
        }
        "internal" => {
            let workers: Vec<_> = app.config.workers.keys().cloned().collect();
            let query = format!(
                "{} SELECT port_id,worker_name,state,
                extract(epoch FROM observed_at)::bigint FROM scoped WHERE worker_name IS NOT NULL",
                super::super::network_evidence::OBSERVED_PORTS
            );
            for row in db.query(
                &query,
                &[&workers, &None::<String>, &json!([]), &None::<String>],
            )? {
                let worker: String = row.get(1);
                let server = servers
                    .iter()
                    .find(|server| server["worker_name"] == worker);
                if server.is_none() {
                    continue;
                }
                let id: Uuid = row.get(0);
                let state: String = row.get(2);
                let at = row
                    .get::<_, Option<i64>>(3)
                    .and_then(|value| u64::try_from(value).ok());
                let status = match state.as_str() {
                    "stale" => "stale",
                    "mismatch" => "failed",
                    _ => "configured",
                };
                push(
                    format!("port:{id}"),
                    ("instance", server),
                    ("bridge", server),
                    "L2",
                    status,
                    at,
                    None,
                );
            }
        }
        _ => unreachable!(),
    }
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    rows.dedup_by(|a, b| a["id"] == b["id"]);
    let (rows, previous_offset, next_offset) = page(rows, input.offset);
    Ok(
        json!({"as_of":now,"kind":input.kind,"coverage":coverage,"rows":rows,
        "previous_offset":previous_offset,"next_offset":next_offset,"edge_bytes":edge_bytes}),
    )
}

fn path_state(state: &str) -> &'static str {
    match state {
        "current" => "observed",
        "failed" => "failed",
        "stale" => "stale",
        _ => "configured",
    }
}
