use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{Ipv4Addr, SocketAddrV4},
};
use uuid::Uuid;
use vmotter_edge::{
    HttpLoadBalancer, HttpRoute, MAX_BALANCER_TARGETS, MAX_ROUTES, Policy, Status, TcpRoute,
    valid_hostname,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Desired {
    http: Vec<HttpRule>,
    tcp: Vec<TcpRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    load_balancers: Vec<LoadBalancer>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoadBalancer {
    hostname: String,
    targets: Vec<BalancerTarget>,
    #[serde(default = "enabled")]
    public: bool,
}

pub(crate) fn enabled() -> bool {
    true
}

fn private_load_balancer_name(hostname: &str, suffix: &str) -> String {
    let label = hostname.split('.').next().expect("valid hostname");
    format!("{label}.private.{suffix}")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BalancerTarget {
    vm: Uuid,
    port: u16,
}

pub(crate) fn valid_balancer_targets(targets: &[BalancerTarget]) -> bool {
    let mut guests = BTreeSet::new();
    targets.len() <= MAX_BALANCER_TARGETS
        && targets
            .iter()
            .all(|target| target.port > 0 && guests.insert(target.vm))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HttpRule {
    hostname: String,
    vm: Uuid,
    port: u16,
    #[serde(default, skip_serializing_if = "is_unmanaged")]
    managed: bool,
}

fn is_unmanaged(managed: &bool) -> bool {
    !managed
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TcpRule {
    public: SocketAddrV4,
    vm: Uuid,
    port: u16,
}

impl Desired {
    pub(crate) fn has_http_hostname(&self, hostname: &str) -> bool {
        self.http.iter().any(|rule| rule.hostname == hostname)
            || self
                .load_balancers
                .iter()
                .any(|pool| pool.hostname == hostname)
    }

    pub(crate) fn private_load_balancer_names<'a>(
        &'a self,
        suffix: &'a str,
    ) -> impl Iterator<Item = String> + 'a {
        self.load_balancers
            .iter()
            .map(move |pool| private_load_balancer_name(&pool.hostname, suffix))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.http.len() + self.tcp.len() + self.load_balancers.len() <= MAX_ROUTES,
            "too many edge routes"
        );
        let mut names = BTreeSet::new();
        let mut sockets = BTreeSet::new();
        ensure!(
            self.load_balancers
                .iter()
                .all(|pool| valid_hostname(&pool.hostname)
                    && names.insert(&pool.hostname)
                    && valid_balancer_targets(&pool.targets)),
            "invalid or duplicate load balancer"
        );
        ensure!(
            self.http.iter().all(|route| route.port > 0
                && valid_hostname(&route.hostname)
                && names.insert(&route.hostname)),
            "invalid or duplicate HTTP route"
        );
        ensure!(
            self.tcp.iter().all(|route| route.port > 0
                && route.public.port() > 0
                && sockets.insert(route.public)),
            "invalid or duplicate TCP route"
        );
        Ok(())
    }

    pub(crate) fn merge_gateway_routes(&self, policy: &mut Policy, routes: Vec<HttpLoadBalancer>) {
        let occupied: BTreeSet<&str> = self
            .http
            .iter()
            .map(|rule| rule.hostname.as_str())
            .chain(
                self.load_balancers
                    .iter()
                    .map(|pool| pool.hostname.as_str()),
            )
            .collect();
        let capacity =
            MAX_ROUTES.saturating_sub(self.http.len() + self.tcp.len() + self.load_balancers.len());
        policy.load_balancers.extend(
            routes
                .into_iter()
                .filter(|route| !occupied.contains(route.hostname.as_str()))
                .take(capacity),
        );
    }

    pub(crate) fn resolve(
        &self,
        addresses: &HashMap<Uuid, Ipv4Addr>,
        private_suffix: Option<&str>,
    ) -> Policy {
        Policy {
            http: self
                .http
                .iter()
                .filter_map(|http| {
                    let ip = addresses.get(&http.vm)?;
                    Some(HttpRoute {
                        hostname: http.hostname.clone(),
                        target: SocketAddrV4::new(*ip, http.port),
                    })
                })
                .collect(),
            tcp: self
                .tcp
                .iter()
                .filter_map(|tcp| {
                    let ip = addresses.get(&tcp.vm)?;
                    Some(TcpRoute {
                        public: tcp.public,
                        target: SocketAddrV4::new(*ip, tcp.port),
                    })
                })
                .collect(),
            load_balancers: self
                .load_balancers
                .iter()
                .map(|pool| HttpLoadBalancer {
                    validity: None,
                    resource_id: None,
                    hostname: pool.hostname.clone(),
                    public: pool.public,
                    private_hostname: private_suffix
                        .map(|suffix| private_load_balancer_name(&pool.hostname, suffix)),
                    targets: pool
                        .targets
                        .iter()
                        .filter_map(|target| {
                            let ip = addresses.get(&target.vm)?;
                            Some(SocketAddrV4::new(*ip, target.port))
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

pub(crate) fn public_ssh_routes() -> Result<Option<BTreeMap<Uuid, Ipv4Addr>>> {
    let row = crate::storage::connect()?.query_one(
        "SELECT policy, COALESCE(status->>'applied' = 'true', false)
         FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    let desired: Desired = serde_json::from_value(row.get(0))?;
    let mut routes = BTreeMap::new();
    for route in desired.tcp {
        let address = *route.public.ip();
        if route.public.port() == 22 && route.port == 22 && public_address(address) {
            routes
                .entry(route.vm)
                .and_modify(|ip: &mut Ipv4Addr| *ip = (*ip).min(address))
                .or_insert(address);
        }
    }
    let applied: bool = row.get(1);
    Ok((routes.is_empty() || applied).then_some(routes))
}

pub(crate) fn public_address(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || a >= 224
        || address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_documentation()
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && (18..=19).contains(&b))
        || (a == 192 && b == 0 && c == 0))
}

#[derive(Serialize)]
pub(crate) struct LoadBalancerView {
    id: Uuid,
    private_hostname: Option<String>,
    project_id: String,
    #[serde(flatten)]
    configuration: LoadBalancer,
}

pub(crate) fn list_load_balancers(private_suffix: Option<&str>) -> Result<Vec<LoadBalancerView>> {
    let rows = crate::storage::connect()?.query(
        "SELECT identity.id, identity.project_id, pool.configuration
         FROM vmotter.edge_policy AS edge
         CROSS JOIN LATERAL jsonb_array_elements(
             COALESCE(edge.policy->'load_balancers', '[]'::jsonb)
         ) AS pool(configuration)
         JOIN vmotter.load_balancer_identities AS identity
             ON identity.hostname = pool.configuration->>'hostname'
         WHERE edge.id
         ORDER BY identity.hostname",
        &[],
    )?;
    rows.into_iter()
        .map(|row| {
            let configuration: LoadBalancer = serde_json::from_value(row.get(2))?;
            Ok(LoadBalancerView {
                id: row.get(0),
                private_hostname: private_suffix
                    .map(|suffix| private_load_balancer_name(&configuration.hostname, suffix)),
                project_id: row.get(1),
                configuration,
            })
        })
        .collect()
}

pub(crate) fn state() -> Result<Value> {
    let row = crate::storage::connect()?.query_one(
        "SELECT jsonb_build_object('generation', generation, 'policy', policy, 'status', status, 'reported_at', reported_at)
         FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    Ok(row.get(0))
}

pub(crate) fn policy() -> Result<(i64, Desired)> {
    let row = crate::storage::connect()?.query_one(
        "SELECT generation, policy FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    let desired = serde_json::from_value(row.get(1)).context("read the edge policy")?;
    Ok((row.get(0), desired))
}

pub(crate) fn save(mut desired: Desired) -> Result<()> {
    let mut client = crate::storage::connect()?;
    let mut tx = client.transaction()?;
    let current = locked_policy(&mut tx)?;
    desired.load_balancers = current.load_balancers;
    desired.http.retain(|route| !route.managed);
    for route in &desired.http {
        ensure!(
            tx.query_opt(
                "SELECT id FROM vmotter.jobs WHERE public_hostname = $1 AND deletion_state IS DISTINCT FROM 'deleted'",
                &[&route.hostname],
            )?.is_none(),
            "a hostname is reserved by an instance"
        );
    }
    check_route_budget(&mut tx, &desired, None, 0)?;
    desired
        .http
        .extend(current.http.into_iter().filter(|route| route.managed));
    desired.validate()?;
    let local: BTreeSet<_> = desired
        .http
        .iter()
        .map(|route| route.vm)
        .chain(desired.tcp.iter().map(|route| route.vm))
        .collect();
    for vm in local {
        ensure!(tx.query_opt(
            "SELECT id FROM vmotter.jobs WHERE monitoring_slot IS NULL AND NOT internal_only AND result->>'id' = $1 AND status = 'succeeded' AND deletion_state IS NULL",
            &[&vm.to_string()],
        )?.is_some(), "an access rule points to a VM that is unavailable or being deleted");
    }
    store_policy(&mut tx, desired)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn save_load_balancer(
    hostname: String,
    targets: Vec<BalancerTarget>,
    create_only: bool,
    public: bool,
    private_enabled: bool,
) -> Result<()> {
    let mut client = crate::storage::connect()?;
    let mut tx = client.transaction()?;
    let mut desired = locked_policy(&mut tx)?;
    let exists = desired
        .load_balancers
        .iter()
        .any(|pool| pool.hostname == hostname);
    if create_only {
        ensure!(!exists, "a load balancer already uses this hostname");
    } else {
        ensure!(exists, "the load balancer no longer exists");
    }
    ensure!(tx.query_opt(
        "SELECT id FROM vmotter.jobs WHERE public_hostname = $1 AND deletion_state IS DISTINCT FROM 'deleted'",
        &[&hostname],
    )?.is_none(), "a hostname is reserved by an instance");
    if private_enabled {
        let label = hostname.split('.').next().expect("valid hostname");
        ensure!(tx.query_opt(
            "SELECT id FROM vmotter.jobs WHERE dns_alias = $1 AND deletion_state IS DISTINCT FROM 'deleted'",
            &[&label],
        )?.is_none(), "the private hostname is reserved by an instance");
    }
    for target in &targets {
        ensure!(
            tx.query_opt(
                "SELECT id FROM vmotter.jobs WHERE monitoring_slot IS NULL AND result->>'id' = $1 AND status = 'succeeded'
             AND deletion_state IS NULL AND result ? 'private_mac' AND (NOT $2 OR NOT internal_only)",
                &[&target.vm.to_string(), &public],
            )?
            .is_some(),
            "a load balancer target has no available private NIC"
        );
    }
    desired
        .load_balancers
        .retain(|pool| pool.hostname != hostname);
    desired.load_balancers.push(LoadBalancer {
        hostname,
        targets,
        public,
    });
    desired
        .load_balancers
        .sort_unstable_by(|a, b| a.hostname.cmp(&b.hostname));
    check_route_budget(&mut tx, &desired, None, 0)?;
    desired.validate()?;
    store_policy(&mut tx, desired)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn delete_load_balancer(hostname: &str) -> Result<()> {
    let mut client = crate::storage::connect()?;
    let mut tx = client.transaction()?;
    let mut desired = locked_policy(&mut tx)?;
    let before = desired.load_balancers.len();
    desired
        .load_balancers
        .retain(|pool| pool.hostname != hostname);
    if desired.load_balancers.len() != before {
        store_policy(&mut tx, desired)?;
    }
    tx.commit()?;
    Ok(())
}

fn store_policy(tx: &mut postgres::Transaction<'_>, desired: Desired) -> Result<()> {
    let value = serde_json::to_value(desired)?;
    tx.execute(
        "UPDATE vmotter.edge_policy SET generation = generation + 1, policy = $1, status = NULL, reported_at = NULL WHERE id",
        &[&value],
    )?;
    Ok(())
}

fn locked_policy(tx: &mut postgres::Transaction<'_>) -> Result<Desired> {
    let row = tx.query_one(
        "SELECT policy FROM vmotter.edge_policy WHERE id FOR UPDATE",
        &[],
    )?;
    Ok(serde_json::from_value(row.get(0))?)
}

fn check_route_budget(
    tx: &mut postgres::Transaction<'_>,
    policy: &Desired,
    request: Option<Uuid>,
    additional: usize,
) -> Result<()> {
    let row = tx.query_one(
        "SELECT count(*) FROM vmotter.jobs WHERE public_http_port IS NOT NULL
         AND deletion_state IS NULL AND ($1::uuid IS NULL OR request_id <> $1)",
        &[&request],
    )?;
    let reserved = row.get::<_, i64>(0) as usize;
    let manual = policy.http.iter().filter(|route| !route.managed).count()
        + policy.tcp.len()
        + policy.load_balancers.len();
    ensure!(
        reserved + manual + additional <= MAX_ROUTES,
        "the edge has no free HTTP route slots"
    );
    Ok(())
}

pub(crate) fn reserve_hostname(
    tx: &mut postgres::Transaction<'_>,
    hostname: &str,
    request: Uuid,
    publish: bool,
) -> Result<()> {
    let desired = locked_policy(tx)?;
    ensure!(
        !desired
            .http
            .iter()
            .any(|route| !route.managed && route.hostname == hostname)
            && !desired
                .load_balancers
                .iter()
                .any(|pool| pool.hostname == hostname),
        "a manual HTTP route already uses this hostname"
    );
    check_route_budget(tx, &desired, Some(request), usize::from(publish))
}

pub(crate) fn publish_instance(
    tx: &mut postgres::Transaction<'_>,
    hostname: &str,
    vm: Uuid,
    port: u16,
) -> Result<()> {
    let mut desired = locked_policy(tx)?;
    desired.http.push(HttpRule {
        hostname: hostname.into(),
        vm,
        port,
        managed: true,
    });
    desired.validate()?;
    store_policy(tx, desired)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct LoadBalancerHandoff {
    hostname: String,
    port: u16,
    public: bool,
}

impl LoadBalancerHandoff {
    pub(crate) fn probe_hosts(
        &self,
        private_suffix: Option<&str>,
    ) -> impl Iterator<Item = (String, u16)> {
        self.public
            .then(|| (self.hostname.clone(), self.port))
            .into_iter()
            .chain(private_suffix.map(|suffix| {
                (
                    private_load_balancer_name(&self.hostname, suffix),
                    self.port,
                )
            }))
    }
}

fn handoff_targets(desired: &Desired, old: Uuid, new: Uuid) -> Result<Vec<LoadBalancerHandoff>> {
    ensure!(
        !desired.http.iter().any(|route| route.vm == old)
            && !desired.tcp.iter().any(|route| route.vm == old),
        "Move direct HTTP or TCP routes from the previous worker before continuing"
    );
    let mut handoffs = Vec::new();
    for pool in &desired.load_balancers {
        if let Some(previous) = pool.targets.iter().find(|target| target.vm == old) {
            ensure!(
                pool.targets
                    .iter()
                    .all(|target| target.vm != new || target.port == previous.port),
                "replacement VM already has a different port in {}",
                pool.hostname
            );
            handoffs.push(LoadBalancerHandoff {
                hostname: pool.hostname.clone(),
                port: previous.port,
                public: pool.public,
            });
        }
    }
    handoffs.sort_unstable_by(|a, b| a.hostname.cmp(&b.hostname));
    Ok(handoffs)
}

pub(crate) fn planned_handoffs(old: Uuid, new: Uuid) -> Result<Vec<LoadBalancerHandoff>> {
    handoff_targets(&policy()?.1, old, new)
}

pub(crate) fn apply_handoffs(
    tx: &mut postgres::Transaction<'_>,
    old: Uuid,
    new: Uuid,
    verified: &[LoadBalancerHandoff],
) -> Result<()> {
    let mut desired = locked_policy(tx)?;
    ensure!(
        handoff_targets(&desired, old, new)? == verified,
        "Load balancer targets changed during worker replacement; retrying the checks"
    );
    if verified.is_empty() {
        return Ok(());
    }
    for pool in &mut desired.load_balancers {
        if pool.targets.iter().any(|target| target.vm == new) {
            pool.targets.retain(|target| target.vm != old);
        } else if let Some(target) = pool.targets.iter_mut().find(|target| target.vm == old) {
            target.vm = new;
        }
    }
    store_policy(tx, desired)
}

pub(crate) fn retire_instance(tx: &mut postgres::Transaction<'_>, vm: Uuid) -> Result<Option<i64>> {
    let row = tx.query_one(
        "SELECT generation, policy, COALESCE(status->>'applied' = 'true', false) FROM vmotter.edge_policy WHERE id", &[],
    )?;
    let generation: i64 = row.get(0);
    let applied: bool = row.get(2);
    let mut desired: Desired = serde_json::from_value(row.get(1))?;
    let count = desired.http.len()
        + desired.tcp.len()
        + desired
            .load_balancers
            .iter()
            .map(|pool| pool.targets.len())
            .sum::<usize>();
    desired.http.retain(|route| route.vm != vm);
    desired.tcp.retain(|route| route.vm != vm);
    for pool in &mut desired.load_balancers {
        pool.targets.retain(|target| target.vm != vm);
    }
    if count
        != desired.http.len()
            + desired.tcp.len()
            + desired
                .load_balancers
                .iter()
                .map(|pool| pool.targets.len())
                .sum::<usize>()
    {
        let value = serde_json::to_value(desired)?;
        let row = tx.query_one(
            "UPDATE vmotter.edge_policy SET generation = generation + 1, policy = $1, status = NULL, reported_at = NULL
             WHERE id RETURNING generation", &[&value],
        )?;
        return Ok(Some(row.get(0)));
    }
    // A recently removed route may still exist on the edge until it reconciles.
    Ok((generation > 0 && !applied).then_some(generation))
}

pub(crate) fn load_balancer_traffic() -> Result<Option<vmotter_edge::Traffic>> {
    let row = crate::storage::connect()?.query_one(
        "SELECT (SELECT status->'traffic' FROM vmotter.edge_policy WHERE id
         AND reported_at >= now() - interval '90 seconds' AND status->>'applied' = 'true')",
        &[],
    )?;
    row.get::<_, Option<Value>>(0)
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

pub(crate) fn policy_with_identities() -> Result<(i64, Desired, HashMap<String, Uuid>)> {
    let mut client = crate::storage::connect()?;
    let row = client.query_one(
        "SELECT generation, policy, COALESCE(
            (SELECT jsonb_object_agg(hostname, id) FROM vmotter.load_balancer_identities),
            '{}'::jsonb
         ) FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    Ok((
        row.get(0),
        serde_json::from_value(row.get(1))?,
        serde_json::from_value(row.get(2))?,
    ))
}

pub(crate) fn report(status: Status, archive: bool, private_suffix: Option<&str>) -> Result<bool> {
    ensure!(
        status.http_routes.saturating_add(status.tcp_routes) <= MAX_ROUTES
            && status.edge_bytes.as_ref().is_none_or(|sample| {
                sample.seconds.is_finite()
                    && sample.seconds >= 1.0
                    && sample.host.as_deref().is_none_or(valid_hostname)
            })
            && status.traffic.as_ref().is_none_or(|traffic| {
                traffic.window_seconds == 60
                    && traffic.endpoints.len() <= 2 * MAX_ROUTES
                    && traffic
                        .endpoints
                        .keys()
                        .all(|hostname| valid_hostname(hostname))
            })
            && status.traffic_window.as_ref().is_none_or(|window| {
                window.start.is_multiple_of(60)
                    && window.endpoints.len() <= 2 * MAX_ROUTES
                    && window.endpoints.iter().all(|entry| {
                        valid_hostname(&entry.hostname)
                            && entry.counters.errors_5xx <= entry.counters.requests
                    })
            }),
        "invalid edge status"
    );
    let mut client = crate::storage::connect()?;
    let mut tx = client.transaction()?;
    let value = serde_json::to_value(&status)?;
    let updated = tx.execute(
        "UPDATE vmotter.edge_policy SET status = $1, reported_at = now() WHERE id AND generation = $2",
        &[&value, &status.generation],
    )?;
    if updated == 1
        && let Some(offer) = status.gateway_offer
    {
        crate::gateway_publication::acknowledge(&mut tx, offer, status.generation, status.applied)?;
    }
    if updated == 1
        && archive
        && status.applied
        && let Some(window) = status.traffic_window.filter(|window| !window.truncated)
    {
        let start = i64::try_from(window.start)?;
        let pending = serde_json::to_value(window.endpoints)?;
        tx.execute(
            "INSERT INTO vmotter.load_balancer_samples_pending
                 (project_id, load_balancer_id, hostname, window_start, counters)
             SELECT identity.project_id, identity.id, entry.hostname, $1, entry.counters
             FROM jsonb_to_recordset($2::jsonb) AS entry(id uuid, hostname text, counters jsonb)
             JOIN vmotter.load_balancer_identities AS identity ON identity.id = entry.id
             WHERE (entry.hostname = identity.hostname OR entry.hostname =
                     split_part(identity.hostname, '.', 1) || '.private.' || $3)
               AND $1::bigint BETWEEN EXTRACT(EPOCH FROM now()) - 3600
                                  AND EXTRACT(EPOCH FROM now()) - 60
             ON CONFLICT DO NOTHING",
            &[&start, &pending, &private_suffix],
        )?;
    }
    tx.commit()?;
    Ok(updated == 1)
}


pub(crate) fn observed_edge_bytes(db: &mut postgres::Client) -> Result<Option<Value>> {
    Ok(db.query_opt(
        "SELECT status->'edge_bytes' || jsonb_build_object('reported_at',extract(epoch from reported_at)::bigint)
         FROM vmotter.edge_policy WHERE id AND status->>'applied'='true'
         AND reported_at >= now() - interval '90 seconds'
         AND (status->>'generation')::bigint=generation", &[],
    )?.and_then(|row| row.get(0)))
}
