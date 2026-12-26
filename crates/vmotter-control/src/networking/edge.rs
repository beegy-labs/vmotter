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

mod policy_cache;
pub(crate) use policy_cache::route_configuration;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Desired {
    http: Vec<HttpRule>,
    tcp: Vec<TcpRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    load_balancers: Vec<LoadBalancer>,
}

impl Desired {
    pub(crate) fn references_vm(&self, vm: Uuid) -> bool {
        self.http.iter().any(|route| route.vm == vm)
            || self.tcp.iter().any(|route| route.vm == vm)
            || self.load_balancers.iter().any(|pool| pool.targets.iter().any(|target| target.vm == vm))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoadBalancer {
    hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    targets: Vec<BalancerTarget>,
    #[serde(default = "enabled")]
    public: bool,
}

pub(crate) fn enabled() -> bool {
    true
}

pub(crate) fn private_load_balancer_name(hostname: &str, suffix: &str) -> String {
    let label = hostname.split('.').next().expect("valid hostname");
    format!("{label}.private.{suffix}")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BalancerTarget {
    vm: Uuid,
    port: u16,
}

const CONSOLE_PROJECT: &str = crate::jobs::DEFAULT_PROJECT;
const BALANCER_TARGET: &str = "project_id = $1 AND managed_vks_worker_id IS NULL AND worker_group_id IS NULL
    AND worker_release_id IS NULL AND monitoring_slot IS NULL AND network_port_id IS NULL AND status = 'succeeded'
    AND deletion_state IS NULL AND result->>'id' IS NOT NULL AND result->>'private_mac' <> ''";

pub(crate) fn list_balancer_targets() -> Result<Vec<crate::jobs::Job>> {
    Ok(crate::storage::connect()?
        .query(
            &format!("SELECT * FROM vmotter.jobs WHERE {BALANCER_TARGET} ORDER BY created_at DESC, id DESC"),
            &[&CONSOLE_PROJECT],
        )?
        .into_iter()
        .map(crate::jobs::Job::from)
        .collect())
}

fn usable_targets(
    db: &mut impl postgres::GenericClient,
    project: &str,
    targets: &[BalancerTarget],
    public: bool,
) -> Result<BTreeSet<String>> {
    let ids: Vec<_> = targets.iter().map(|target| target.vm.to_string()).collect();
    Ok(db
        .query(
            &format!(
                "SELECT result->>'id' FROM vmotter.jobs WHERE {BALANCER_TARGET}
                  AND result->>'id' = ANY($2) AND (NOT $3 OR NOT internal_only)
                  GROUP BY result->>'id' HAVING count(*) = 1"
            ),
            &[&project, &ids, &public],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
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
    pub(crate) fn public_targets(
        &self,
    ) -> impl Iterator<Item = super::route_evidence::Target> + '_ {
        self.public_target_bindings().map(|(target, _)| target)
    }

    pub(crate) fn public_target_bindings(
        &self,
    ) -> impl Iterator<Item = (super::route_evidence::Target, Option<&str>)> + '_ {
        use super::route_evidence::Target;

        self.http
            .iter()
            .map(|http| (Target {
                kind: "http".into(),
                listener: http.hostname.clone(),
                vm: http.vm,
                port: http.port,
            }, None))
            .chain(self.tcp.iter().map(|tcp| (Target {
                kind: "tcp".into(),
                listener: tcp.public.to_string(),
                vm: tcp.vm,
                port: tcp.port,
            }, None)))
            .chain(
                self.load_balancers
                    .iter()
                    .filter(|pool| pool.public)
                    .flat_map(|pool| {
                        pool.targets.iter().map(|target| (Target {
                            kind: "load_balancers".into(),
                            listener: pool.hostname.clone(),
                            vm: target.vm,
                            port: target.port,
                        }, pool.project_id.as_deref()))
                    }),
            )
    }

    pub(crate) fn has_manual_http_hostname(&self, hostname: &str) -> bool {
        self.http.iter().any(|rule| !rule.managed && rule.hostname == hostname)
    }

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
        let occupied: BTreeSet<String> = self.http.iter().map(|route| route.hostname.clone())
            .chain(policy.load_balancers.iter().flat_map(|pool| {
                std::iter::once(pool.hostname.clone()).chain(pool.private_hostname.clone())
            }))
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
            target_subnets: BTreeMap::new(),
            managed_dhcp: BTreeMap::new(),
            egress_exclusions: BTreeSet::new(),
            withdrawals: Vec::new(),
            gateway_drains: Vec::new(),
            ssh_tls: Vec::new(),
            kubernetes_tls: Vec::new(),
            kubernetes_drains: Default::default(),
            web_aliases: Vec::new(),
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
                            if pool.project_id.is_some() { return None; }
                            let ip = addresses.get(&target.vm)?;
                            Some(SocketAddrV4::new(*ip, target.port))
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    pub(crate) fn resolve_managed_balancers(
        &self,
        policy: &mut Policy,
        addresses: &HashMap<Uuid, (String, ManagedLease)>,
        observed_at: u64,
    ) {
        for (requested, resolved) in self.load_balancers.iter().zip(&mut policy.load_balancers) {
            let Some(project) = &requested.project_id else { continue; };
            let mut candidates = BTreeMap::new();
            let mut scopes = BTreeSet::new();
            let mut until = observed_at.saturating_add(60);
            for target in &requested.targets {
                let Some((owner, lease)) = addresses.get(&target.vm) else { continue; };
                if owner == project && lease.expires_at > observed_at {
                    scopes.insert(lease.vpc);
                    until = until.min(lease.expires_at);
                    candidates.insert(SocketAddrV4::new(lease.address, target.port), lease.subnet);
                }
            }
            if !candidates.is_empty() && scopes.len() == 1 {
                resolved.validity = Some(vmotter_edge::RouteValidity { from: observed_at, until });
                resolved.targets = candidates.keys().copied().collect();
                policy.target_subnets.extend(candidates);
            }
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
    unavailable_targets: usize,
    #[serde(flatten)]
    configuration: LoadBalancer,
}

pub(crate) fn list_load_balancers(project: &str, subnets: &[Uuid], private_suffix: Option<&str>) -> Result<Vec<LoadBalancerView>> {
    let mut db = crate::storage::connect()?;
    let rows = db.query(
        "SELECT identity.id, identity.project_id, pool.configuration
         FROM vmotter.edge_policy AS edge
         CROSS JOIN LATERAL jsonb_array_elements(
             COALESCE(edge.policy->'load_balancers', '[]'::jsonb)
         ) AS pool(configuration)
         JOIN vmotter.load_balancer_identities AS identity
             ON identity.hostname = pool.configuration->>'hostname'
         WHERE edge.id AND identity.project_id = $1
         ORDER BY identity.hostname",
        &[&project],
    )?;
    rows.into_iter()
        .map(|row| {
            let mut configuration: LoadBalancer = serde_json::from_value(row.get(2))?;
            let project_id: String = row.get(1);
            let eligible = if configuration.project_id.is_some() {
                managed_target_ids(&mut db, project, &configuration.targets, subnets)?
            } else {
                usable_targets(&mut db, project, &configuration.targets, configuration.public)?
            };
            let total = configuration.targets.len();
            configuration
                .targets
                .retain(|target| eligible.contains(&target.vm.to_string()));
            Ok(LoadBalancerView {
                id: row.get(0),
                private_hostname: private_suffix
                    .map(|suffix| private_load_balancer_name(&configuration.hostname, suffix)),
                project_id,
                unavailable_targets: total - configuration.targets.len(),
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
    read_policy(&mut crate::storage::connect()?)
}

pub(crate) fn dhcp_reservations(
    subnets: &BTreeSet<Uuid>,
    excluded: &[String],
) -> Result<BTreeMap<Uuid, vmotter_edge::DhcpSubnet>> {
    let ids: Vec<_> = subnets.iter().copied().collect();
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    // Once an address was offered to Edge DHCP, removing that subnet from the
    // current config cannot turn its release into a local-only operation.
    tx.execute(
        "UPDATE vmotter.network_ports p SET edge_withdrawal_required=true
         FROM vmotter.subnets s
         WHERE p.subnet_id=s.id AND s.id=ANY($1) AND NOT s.external_dhcp
           AND p.released_at IS NULL AND p.withdrawn_at IS NULL AND NOT p.edge_withdrawal_required
           AND NOT EXISTS (SELECT 1 FROM unnest($2::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)",
        &[&ids, &excluded],
    )?;
    let mut reservations = BTreeMap::new();
    for row in tx.query(
        "SELECT s.id,p.id,host(p.address),p.mac::text,v.id,host(network(s.prefix)),masklen(s.prefix) FROM vmotter.subnets s
         JOIN vmotter.vpcs v ON v.id=s.vpc_id
         LEFT JOIN vmotter.network_ports p ON p.subnet_id=s.id AND p.released_at IS NULL AND p.withdrawn_at IS NULL
             AND p.edge_withdrawal_required
         WHERE s.id=ANY($1) AND NOT s.external_dhcp
           AND NOT EXISTS (SELECT 1 FROM unnest($2::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)
         ORDER BY s.id,p.address",
        &[&ids,&excluded],
    )? {
        let entries = match reservations.entry(row.get::<_, Uuid>(0)) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(vmotter_edge::DhcpSubnet {
                vpc: row.get(4), network: row.get::<_, String>(5).parse()?,
                prefix: u8::try_from(row.get::<_, i32>(6))?, reservations: Vec::new(),
            }),
        };
        if let Some(port) = row.get::<_, Option<Uuid>>(1) {
            entries.reservations.push(vmotter_edge::DhcpReservation {
                address: row.get::<_, String>(2).parse()?,
                mac: row.get(3),
                label: format!("p-{}", port.simple()),
            });
        }
    }
    ensure!(
        reservations.len() == subnets.len(),
        "each Edge DHCP subnet must be managed and non-overlapping"
    );
    tx.commit()?;
    Ok(reservations)
}

pub(crate) fn read_policy(db: &mut postgres::Client) -> Result<(i64, Desired)> {
    let row = db.query_one(
        "SELECT generation, policy FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    let desired = serde_json::from_value(row.get(1)).context("read the edge policy")?;
    Ok((row.get(0), desired))
}

#[derive(Debug)]
pub(crate) struct GatewayHostnameConflict;

impl std::fmt::Display for GatewayHostnameConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "this hostname is reserved for a VKS Gateway")
    }
}

impl std::error::Error for GatewayHostnameConflict {}

pub(crate) fn save(mut desired: Desired, gateway_hostnames: &BTreeSet<String>) -> Result<()> {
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
    let existing_http: BTreeSet<_> = current
        .http
        .iter()
        .filter(|rule| !rule.managed)
        .map(|rule| (rule.hostname.as_str(), rule.vm, rule.port))
        .collect();
    if desired.http.iter().any(|rule| {
        gateway_hostnames.contains(&rule.hostname)
            && !existing_http.contains(&(rule.hostname.as_str(), rule.vm, rule.port))
    }) {
        return Err(GatewayHostnameConflict.into());
    }
    let existing_tcp: BTreeSet<_> = current
        .tcp
        .iter()
        .map(|rule| (rule.public, rule.vm, rule.port))
        .collect();
    let new_targets: Vec<_> = desired
        .http
        .iter()
        .filter(|rule| {
            !rule.managed && !existing_http.contains(&(rule.hostname.as_str(), rule.vm, rule.port))
        })
        .map(|rule| BalancerTarget {
            vm: rule.vm,
            port: rule.port,
        })
        .chain(
            desired
                .tcp
                .iter()
                .filter(|rule| !existing_tcp.contains(&(rule.public, rule.vm, rule.port)))
                .map(|rule| BalancerTarget {
                    vm: rule.vm,
                    port: rule.port,
                }),
        )
        .collect();
    let allowed = usable_targets(&mut tx, CONSOLE_PROJECT, &new_targets, true)?;
    for target in &new_targets {
        ensure!(
            allowed.contains(&target.vm.to_string()),
            "an access rule points to a VM that is unavailable or being deleted"
        );
    }
    desired
        .http
        .extend(current.http.into_iter().filter(|route| route.managed));
    desired.validate()?;
    store_policy(&mut tx, desired)?;
    tx.commit()?;
    Ok(())
}

fn managed_target_ids(
    db: &mut impl postgres::GenericClient,
    project: &str,
    targets: &[BalancerTarget],
    subnets: &[Uuid],
) -> Result<BTreeSet<String>> {
    let ids: Vec<_> = targets.iter().map(|target| target.vm.to_string()).collect();
    let (eligible, scopes) = super::managed_balancers::eligible(db, project, &ids, subnets)?;
    ensure!(scopes.len() <= 1, "a managed load balancer needs targets in one VPC");
    Ok(eligible)
}

pub(crate) fn save_load_balancer(
    project: &str,
    subnets: &[Uuid],
    hostname: String,
    targets: Vec<BalancerTarget>,
    create_only: bool,
    public: bool,
    private_enabled: bool,
    replace_unavailable_targets: bool,
) -> Result<()> {
    let mut client = crate::storage::connect()?;
    let mut tx = client.transaction()?;
    let mut desired = locked_policy(&mut tx)?;
    let previous = desired
        .load_balancers
        .iter()
        .find(|pool| pool.hostname == hostname);
    if create_only {
        ensure!(
            previous.is_none(),
            "a load balancer already uses this hostname"
        );
    } else {
        let previous = previous.context("the load balancer no longer exists")?;
        ensure!(tx.query_opt(
            "SELECT id FROM vmotter.load_balancer_identities WHERE hostname=$1 AND project_id=$2",
            &[&hostname, &project],
        )?.is_some(), "the load balancer no longer exists");
        if !replace_unavailable_targets {
            let available = if previous.project_id.is_some() {
                managed_target_ids(&mut tx, project, &previous.targets, subnets)?
            } else {
                usable_targets(&mut tx, project, &previous.targets, previous.public)?
            };
            ensure!(available.len() == previous.targets.len(),
                "replacing unavailable targets requires explicit confirmation");
        }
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
    let shared = project == CONSOLE_PROJECT
        && usable_targets(&mut tx, project, &targets, public)?.len() == targets.len();
    if !shared {
        ensure!(
            managed_target_ids(&mut tx, project, &targets, subnets)?.len() == targets.len(),
            "choose eligible targets on the shared guest network or in one managed VPC"
        );
    }
    desired
        .load_balancers
        .retain(|pool| pool.hostname != hostname);
    desired.load_balancers.push(LoadBalancer {
        hostname,
        project_id: (!shared).then(|| project.to_owned()),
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

pub(crate) fn delete_load_balancer(hostname: &str, project: &str) -> Result<()> {
    let mut client = crate::storage::connect()?;
    let mut tx = client.transaction()?;
    let mut desired = locked_policy(&mut tx)?;
    if tx
        .query_opt(
            "SELECT id FROM vmotter.load_balancer_identities WHERE hostname=$1 AND project_id=$2",
            &[&hostname, &project],
        )?
        .is_none()
    {
        return Ok(());
    }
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
        !desired.has_manual_http_hostname(hostname)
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

pub(crate) fn retire_instance(
    tx: &mut postgres::Transaction<'_>,
    vm: Uuid,
    require_new_edge_snapshot: bool,
) -> Result<Option<i64>> {
    let row = tx.query_one(
        "SELECT generation, policy, COALESCE(status->>'applied' = 'true', false) FROM vmotter.edge_policy WHERE id FOR UPDATE", &[],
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
    if require_new_edge_snapshot || count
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

pub(crate) fn load_balancer_traffic(project: &str, private_suffix: Option<&str>) -> Result<Option<vmotter_edge::Traffic>> {
    let mut db = crate::storage::connect()?;
    let row = db.query_one(
        "SELECT (SELECT status->'traffic' FROM vmotter.edge_policy WHERE id
         AND reported_at >= now() - interval '90 seconds' AND status->>'applied' = 'true')",
        &[],
    )?;
    let Some(value) = row.get::<_, Option<Value>>(0) else { return Ok(None); };
    let mut traffic: vmotter_edge::Traffic = serde_json::from_value(value)?;
    let mut owned = BTreeSet::new();
    for row in db.query("SELECT b.hostname FROM vmotter.load_balancer_identities b
        LEFT JOIN vmotter.observation_balancer_policy p ON p.balancer_id=b.id
        WHERE b.project_id=$1 AND coalesce(p.mode,'legacy') IN ('legacy','shadow')", &[&project])? {
        let hostname: String = row.get(0);
        if let Some(suffix) = private_suffix {
            owned.insert(private_load_balancer_name(&hostname, suffix));
        }
        owned.insert(hostname);
    }
    traffic.endpoints.retain(|host,_| owned.contains(host));
    Ok(Some(traffic))
}

fn read_route_configuration(client: &mut postgres::Client) -> Result<PolicyConfiguration> {
    let row = client.query_one(
        "SELECT generation, policy, COALESCE(
            (SELECT jsonb_object_agg(hostname, id) FROM vmotter.load_balancer_identities),
            '{}'::jsonb
         ) FROM vmotter.edge_policy WHERE id",
        &[],
    )?;
    Ok(PolicyConfiguration {
        generation: row.get(0),
        desired: serde_json::from_value(row.get(1))?,
        identities: serde_json::from_value(row.get(2))?,
    })
}

pub(crate) struct PolicyConfiguration {
    pub(crate) generation: i64,
    pub(crate) desired: Desired,
    pub(crate) identities: HashMap<String, Uuid>,
}

pub(crate) fn withdrawals(subnets: &BTreeSet<Uuid>) -> Result<Vec<vmotter_edge::Withdrawal>> {
    let subnets: Vec<_> = subnets.iter().copied().collect();
    let offer = Uuid::new_v4();
    let rows = crate::storage::connect()?.query(
        "WITH pending AS (
            SELECT p.id FROM vmotter.network_ports p
            WHERE p.subnet_id=ANY($1) AND p.released_at IS NULL AND p.edge_withdrawal_required
              AND p.edge_withdrawn_at IS NULL AND p.withdrawn_at < now()-interval '1 hour'
              AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
              AND NOT EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.network_port_id=p.id AND j.deletion_state IS DISTINCT FROM 'deleted')
            ORDER BY p.edge_withdrawal_offered_at NULLS FIRST, p.withdrawn_at, p.id
            LIMIT $2 FOR UPDATE SKIP LOCKED
         )
         UPDATE vmotter.network_ports p
         SET edge_withdrawal_offer=$3, edge_withdrawal_offered_at=now()
         FROM pending WHERE p.id=pending.id
         RETURNING p.id, p.subnet_id, host(p.address)",
        &[&subnets, &(vmotter_edge::MAX_WITHDRAWALS as i64), &offer],
    )?;
    rows.iter()
        .map(|row| {
            Ok(vmotter_edge::Withdrawal {
                port: row.get(0),
                offer,
                subnet: row.get(1),
                address: row.get::<_, String>(2).parse()?,
            })
        })
        .collect()
}

fn acknowledge_withdrawals(
    tx: &mut postgres::Transaction<'_>,
    withdrawals: &[vmotter_edge::Withdrawal],
    subnets: &BTreeSet<Uuid>,
) -> Result<()> {
    let configured: Vec<_> = subnets.iter().copied().collect();
    tx.execute(
        "UPDATE vmotter.network_ports p SET edge_withdrawn_at=now(), released_at=now()
         FROM jsonb_to_recordset($1::jsonb) AS ack(port uuid, offer uuid, subnet uuid, address inet)
         WHERE p.id=ack.port AND p.edge_withdrawal_offer=ack.offer
           AND p.subnet_id=ack.subnet AND p.address=ack.address
           AND p.subnet_id=ANY($2) AND p.released_at IS NULL AND p.edge_withdrawal_required
           AND p.edge_withdrawn_at IS NULL AND p.withdrawn_at < now()-interval '1 hour'
           AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
           AND NOT EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.network_port_id=p.id AND j.deletion_state IS DISTINCT FROM 'deleted')",
        &[&serde_json::to_value(withdrawals)?, &configured],
    )?;
    Ok(())
}

pub(crate) fn report(
    status: Status,
    archive: bool,
    monitor: bool,
    private_suffix: Option<&str>,
    managed_subnets: &BTreeSet<Uuid>,
) -> Result<bool> {
    ensure!(
        status.http_routes.saturating_add(status.tcp_routes) <= MAX_ROUTES
            && status.withdrawn.len() <= vmotter_edge::MAX_WITHDRAWALS
            && status.drained_gateway_ports.len() <= vmotter_edge::MAX_WITHDRAWALS
            && status.drained_kubernetes.len() <= MAX_ROUTES
            && status.managed_leases.as_ref().is_none_or(|leases| {
                let now = crate::clock::epoch_seconds_or_zero();
                leases.len() <= 64 * 256 && leases.iter().all(|lease| {
                    lease.mac.len() == 17 && lease.expires_at <= now.saturating_add(3660)
                })
            })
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
    let leases = value.get("managed_leases").filter(|leases| status.applied && leases.is_array());
    let updated = tx.execute(
        "UPDATE vmotter.edge_policy SET status = $1, reported_at = now(),
             managed_leases = $3, managed_leases_at = CASE WHEN $3::jsonb IS NOT NULL THEN now() END
         WHERE id AND generation = $2",
        &[&value, &status.generation, &leases],
    )?;
    if updated == 1 && monitor && status.applied
        && let Some(sample) = status.edge_bytes.as_ref()
    {
        tx.execute(
            "SELECT vmotter.append_observation_journal(
                 'installation_metric',NULL,id,'edge_meter',NULL,$1)
             FROM vmotter.fleet_installation WHERE singleton",
            &[&serde_json::to_value(sample)?],
        )?;
    }
    if updated == 1 && status.applied && !status.withdrawn.is_empty() {
        acknowledge_withdrawals(&mut tx, &status.withdrawn, managed_subnets)?;
    }
    if updated == 1
        && let Some(offer) = status.gateway_offer
    {
        let drained: Vec<_> = status.drained_gateway_ports.into_iter().collect();
        crate::gateway_publication::acknowledge(&mut tx, offer, status.generation, status.applied, &drained)?;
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

pub(crate) struct ManagedLease {
    pub(crate) subnet: Uuid,
    pub(crate) vpc: Uuid,
    pub(crate) address: Ipv4Addr,
    pub(crate) expires_at: u64,
}

pub(crate) fn managed_lease_confirmed(port: Uuid) -> Result<bool> {
    Ok(crate::storage::connect()?.query_one(
        "SELECT EXISTS (SELECT 1 FROM vmotter.active_edge_leases WHERE port_id=$1)",
        &[&port],
    )?.get(0))
}

pub(crate) fn observed_vks_leases(
    subnets: &BTreeSet<Uuid>,
) -> Result<HashMap<Uuid, ManagedLease>> {
    if subnets.is_empty() { return Ok(HashMap::new()); }
    let ids: Vec<_> = subnets.iter().copied().collect();
    let rows = crate::storage::connect()?.query(
        "SELECT b.vm_id, p.subnet_id, host(p.address), MIN(lease.expires_at),v.id
         FROM vmotter.active_edge_leases lease
         JOIN vmotter.network_ports p ON p.id=lease.port_id
         JOIN vmotter.network_port_bindings b ON b.port_id=p.id
         JOIN vmotter.network_port_evidence nic ON nic.binding_id=b.id
         JOIN vmotter.jobs j ON j.result->>'id'=b.vm_id::text AND j.host=(
             SELECT worker_name FROM vmotter.fleet_hosts WHERE id=b.host_id)
         JOIN vmotter.subnets s ON s.id=p.subnet_id JOIN vmotter.vpcs v ON v.id=s.vpc_id
         JOIN vmotter.worker_group g ON g.id=j.worker_group_id AND g.subnet_id=p.subnet_id AND g.project_id=j.project_id
         WHERE nic.state='connected' AND nic.observed_at>now()-interval '90 seconds'
           AND p.subnet_id=ANY($1)
           AND j.project_id=v.project_id AND j.status='succeeded'
           AND j.deletion_state IS NULL AND j.network_port_id=p.id AND j.worker_node_ready
           AND b.cluster_id='default' AND j.worker_node_uid=b.node_uid::text
         GROUP BY b.vm_id,p.subnet_id,p.address,v.id",
        &[&ids],
    )?;
    let mut leases = HashMap::new();
    let mut ambiguous = BTreeSet::new();
    for row in rows {
        let id: Uuid = row.get(0);
        if leases.insert(id, ManagedLease { subnet: row.get(1), vpc: row.get(4), address: row.get::<_, String>(2).parse()?,
            expires_at: u64::try_from(row.get::<_, i64>(3))?, }).is_some() {
            ambiguous.insert(id);
        }
    }
    leases.retain(|id, _| !ambiguous.contains(id));
    Ok(leases)
}

pub(crate) fn observed_edge_bytes(db: &mut postgres::Client) -> Result<Option<Value>> {
    Ok(db.query_opt(
        "SELECT status->'edge_bytes' || jsonb_build_object('reported_at',extract(epoch from reported_at)::bigint)
         FROM vmotter.edge_policy WHERE id AND status->>'applied'='true'
         AND reported_at >= now() - interval '90 seconds'
         AND (status->>'generation')::bigint=generation", &[],
    )?.and_then(|row| row.get(0)))
}

#[cfg(test)]
mod target_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn existing_private_load_balancer_keeps_its_hostname() {
        let desired = Desired {
            http: Vec::new(),
            tcp: Vec::new(),
            load_balancers: vec![LoadBalancer {
                hostname: "lb-test.example.com".to_owned(),
                project_id: None,
                targets: vec![BalancerTarget { vm: Uuid::new_v4(), port: 80 }],
                public: false,
            }],
        };
        let mut policy = desired.resolve(&HashMap::new(), Some("example.net"));
        let route = |hostname: &str| HttpLoadBalancer {
            hostname: hostname.to_owned(),
            validity: None,
            resource_id: None,
            targets: Vec::new(),
            public: true,
            private_hostname: None,
        };
        desired.merge_gateway_routes(&mut policy, vec![
            route("lb-test.private.example.net"),
            route("vks.example.com"),
        ]);
        assert_eq!(policy.load_balancers.len(), 2);
        assert_eq!(policy.load_balancers[0].private_hostname.as_deref(), Some("lb-test.private.example.net"));
        assert_eq!(policy.load_balancers[1].hostname, "vks.example.com");
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn dhcp_evidence_survives_route_revisions_until_invalidated() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let port: Uuid = db.query_one(
            "WITH region AS (INSERT INTO vmotter.network_regions(name)
                VALUES ('lease-test') RETURNING id),
             zone AS (INSERT INTO vmotter.network_zones(region_id,name)
                SELECT id,'lease-test-a' FROM region RETURNING id,region_id),
             vpc AS (INSERT INTO vmotter.vpcs(project_id,region_id,name)
                SELECT 'default',id,'lease-test' FROM region RETURNING id),
             subnet AS (INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix)
                SELECT vpc.id,zone.id,zone.region_id,'lease-test','172.30.62.0/24'
                FROM vpc CROSS JOIN zone RETURNING id)
             INSERT INTO vmotter.network_ports(request_id,subnet_id,address,mac)
                SELECT gen_random_uuid(),id,'172.30.62.2','02:00:00:00:62:02'
                FROM subnet RETURNING id",
            &[],
        )?.get(0);
        let subnet: Uuid = db.query_one(
            "SELECT subnet_id FROM vmotter.network_ports WHERE id=$1", &[&port],
        )?.get(0);
        let expires_at = crate::clock::epoch_seconds()? + 300;
        let report_lease = |generation, applied| -> Result<bool> {
            let status = serde_json::from_value(json!({
                "generation": generation, "applied": applied, "http_routes": 0, "tcp_routes": 0,
                "managed_leases": [{"subnet": subnet, "address": "172.30.62.2",
                                    "mac": "02:00:00:00:62:02", "expires_at": expires_at}]
            }))?;
            report(status, false, false, None, &BTreeSet::from([subnet]))
        };
        db.execute("UPDATE vmotter.edge_policy SET generation=1 WHERE id", &[])?;
        assert!(report_lease(1, true)?);
        assert!(managed_lease_confirmed(port)?);
        db.execute(
            "UPDATE vmotter.edge_policy SET generation=2, status=NULL, reported_at=NULL WHERE id", &[],
        )?;
        assert!(managed_lease_confirmed(port)?);
        assert!(!report_lease(1, false)?);
        assert!(managed_lease_confirmed(port)?);
        db.execute(
            "UPDATE vmotter.edge_policy SET managed_leases_at=now()-interval '91 seconds' WHERE id", &[],
        )?;
        assert!(!managed_lease_confirmed(port)?);
        assert!(report_lease(2, true)?);
        db.execute(
            "UPDATE vmotter.network_ports SET mac='02:00:00:00:62:03' WHERE id=$1", &[&port],
        )?;
        assert!(!managed_lease_confirmed(port)?);
        db.execute(
            "UPDATE vmotter.network_ports SET mac='02:00:00:00:62:02' WHERE id=$1", &[&port],
        )?;
        assert!(managed_lease_confirmed(port)?);
        assert!(report_lease(2, false)?);
        assert!(!managed_lease_confirmed(port)?);
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn load_balancer_targets_deny_managed_workers_and_preserve_legacy_routes() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.execute(
            "INSERT INTO vmotter.worker_releases (id,spec) VALUES ('fixture','{}')",
            &[],
        )?;
        db.execute(
            "INSERT INTO vmotter.worker_group (id,release_id,desired_count)
                    VALUES ('default','fixture',2)",
            &[],
        )?;
        let vm = Uuid::new_v4();
        let release_worker = Uuid::new_v4();
        let group_worker = Uuid::new_v4();
        let monitor = Uuid::new_v4();
        let deleting = Uuid::new_v4();
        for (uuid, release, group, slot, deletion) in [
            (vm, None, None, None, None),
            (release_worker, Some("fixture"), None, None, None),
            (group_worker, None, Some("default"), None, None),
            (monitor, None, None, Some(1_i32), None),
            (deleting, None, None, None, Some("queued")),
        ] {
            let result = json!({"id":uuid,"private_mac":"52:54:00:00:00:20"});
            db.execute(
                "INSERT INTO vmotter.jobs
                 (id,request_id,host,name,image,status,result,worker_release_id,worker_group_id,monitoring_slot,deletion_state,private_dns_label,public_dns_label)
                 VALUES (gen_random_uuid(),gen_random_uuid(),'host','vm','image','succeeded',$1,$2,$3,$4,$5,gen_random_uuid()::text,gen_random_uuid()::text)",
                &[&result,&release,&group,&slot,&deletion],
            )?;
        }
        let candidates = list_balancer_targets()?;
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].result.as_ref().unwrap()["id"], vm.to_string());
        let hostname = "lb-example.example.com";
        let targets = |vm| vec![BalancerTarget { vm, port: 80 }];
        for blocked in [release_worker, group_worker, monitor, deleting] {
            assert!(
                save_load_balancer(CONSOLE_PROJECT, &[], hostname.into(), targets(blocked), true, true, false, false)
                    .is_err()
            );
        }
        let legacy = json!({"http":[],"tcp":[],"load_balancers":[
            {"hostname":hostname,"public":true,"targets":[{"vm":group_worker,"port":80}]}
        ]});
        db.execute(
            "UPDATE vmotter.edge_policy SET policy=$1 WHERE id",
            &[&legacy],
        )?;
        let view = serde_json::to_value(list_load_balancers(CONSOLE_PROJECT, &[], None)?)?;
        assert_eq!(view[0]["unavailable_targets"], 1);
        assert_eq!(view[0]["targets"], json!([]));
        assert!(!view.to_string().contains(&group_worker.to_string()));
        assert!(
            save_load_balancer(CONSOLE_PROJECT, &[], hostname.into(), targets(vm), false, true, false, false).is_err()
        );
        assert_eq!(state()?["policy"], legacy);
        save_load_balancer(CONSOLE_PROJECT, &[], hostname.into(), targets(vm), false, true, false, true)?;
        assert_eq!(
            state()?["policy"]["load_balancers"][0]["targets"][0]["vm"],
            vm.to_string()
        );
        let legacy_route = json!({"http":[{"hostname":"gateway.example.com","vm":vm,"port":80}],"tcp":[]});
        let reserved = BTreeSet::from(["gateway.example.com".to_owned()]);
        let error = save(serde_json::from_value(legacy_route.clone())?, &reserved).unwrap_err();
        assert!(error.is::<GatewayHostnameConflict>());
        save(serde_json::from_value(legacy_route.clone())?, &BTreeSet::new())?;
        save(serde_json::from_value(legacy_route)?, &reserved)?;
        let invalid = json!({"http":[{"hostname":"direct.example.com","vm":group_worker,"port":80}],"tcp":[]});
        assert!(save(serde_json::from_value(invalid)?, &BTreeSet::new()).is_err());
        Ok(())
    }
}
