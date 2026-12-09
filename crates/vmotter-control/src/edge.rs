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

pub(crate) fn save(desired: Desired) -> Result<()> {
    let mut client = jobs::connect()?;
    let mut tx = client.transaction()?;
    tx.query_one(
        "SELECT id FROM vmotter.edge_policy WHERE id FOR UPDATE",
        &[],
    )?;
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
