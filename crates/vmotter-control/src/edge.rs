use crate::jobs;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    net::{Ipv4Addr, SocketAddrV4},
};
use uuid::Uuid;
use vmotter_edge::{HttpRoute, Policy, Status, TcpRoute, valid_hostname};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Desired {
    http: Vec<HttpRule>,
    tcp: Vec<TcpRule>,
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
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.http.len() + self.tcp.len() <= 256,
            "too many edge routes"
        );
        let mut names = BTreeSet::new();
        let mut sockets = BTreeSet::new();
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

    pub(crate) fn resolve(&self, addresses: &HashMap<Uuid, Ipv4Addr>) -> Policy {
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
        }
    }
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
    let value = serde_json::to_value(desired)?;
    tx.execute(
        "UPDATE vmotter.edge_policy SET generation = generation + 1, policy = $1, status = NULL, reported_at = NULL WHERE id",
        &[&value],
    )?;
    tx.commit()?;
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
    let manual = policy.http.iter().filter(|route| !route.managed).count() + policy.tcp.len();
    ensure!(
        reserved + manual + additional <= 256,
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
            .any(|route| !route.managed && route.hostname == hostname),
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
    let policy = serde_json::to_value(desired)?;
    tx.execute(
        "UPDATE vmotter.edge_policy SET generation = generation + 1, policy = $1, status = NULL, reported_at = NULL WHERE id",
        &[&policy],
    )?;
    Ok(())
}

pub(crate) fn retire_instance(tx: &mut postgres::Transaction<'_>, vm: Uuid) -> Result<Option<i64>> {
    let row = tx.query_one(
        "SELECT generation, policy, COALESCE(status->>'applied' = 'true', false) FROM vmotter.edge_policy WHERE id", &[],
    )?;
    let generation: i64 = row.get(0);
    let applied: bool = row.get(2);
    let mut desired: Desired = serde_json::from_value(row.get(1))?;
    let count = desired.http.len() + desired.tcp.len();
    desired.http.retain(|route| route.vm != vm);
    desired.tcp.retain(|route| route.vm != vm);
    if count != desired.http.len() + desired.tcp.len() {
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
        status.http_routes + status.tcp_routes <= 256,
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
