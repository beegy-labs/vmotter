use crate::jobs;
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
struct LoadBalancer {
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
    let row = jobs::connect()?.query_one(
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

pub(crate) fn state() -> Result<Value> {
    let row = jobs::connect()?.query_one(
        "SELECT jsonb_build_object('generation', generation, 'policy', policy, 'status', status, 'reported_at', reported_at)
         FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    Ok(row.get(0))
}

pub(crate) fn policy() -> Result<(i64, Desired)> {
    let row = jobs::connect()?.query_one(
        "SELECT generation, policy FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    let desired = serde_json::from_value(row.get(1)).context("read the edge policy")?;
    Ok((row.get(0), desired))
}

pub(crate) fn save(mut desired: Desired) -> Result<()> {
    let mut client = jobs::connect()?;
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
            "SELECT id FROM vmotter.jobs WHERE result->>'id' = $1 AND status = 'succeeded' AND deletion_state IS NULL",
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
    let mut client = jobs::connect()?;
    let mut tx = client.transaction()?;
    let mut desired = locked_policy(&mut tx)?;
    ensure!(
        !create_only
            || !desired
                .load_balancers
                .iter()
                .any(|pool| pool.hostname == hostname),
        "a load balancer already uses this hostname"
    );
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
                "SELECT id FROM vmotter.jobs WHERE result->>'id' = $1 AND status = 'succeeded'
             AND deletion_state IS NULL AND result ? 'private_mac'",
                &[&target.vm.to_string()],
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
    let mut client = jobs::connect()?;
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

pub(crate) fn report(status: Status) -> Result<()> {
    ensure!(
        status.http_routes + status.tcp_routes <= MAX_ROUTES,
        "invalid edge status"
    );
    let generation = status.generation;
    let value = serde_json::to_value(status)?;
    jobs::connect()?.execute(
        "UPDATE vmotter.edge_policy SET status = $1, reported_at = now() WHERE id AND generation = $2",
        &[&value, &generation],
    )?;
    Ok(())
}
