//! Operator-only bootstrap for dedicated, pre-registered machines.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::os::fd::AsFd;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    net::Ipv4Addr,
    path::Path,
    process::{Command, Stdio},
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Node {
    name: String,
    ip: Ipv4Addr,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Cluster {
    id: Uuid,
    reservation: Uuid,
    project: Uuid,
    master: Node,
    workers: Vec<Node>,
    initialized: bool,
    ready: bool,
}

impl Cluster {
    fn nodes(&self) -> impl Iterator<Item = &Node> {
        std::iter::once(&self.master).chain(&self.workers)
    }
}

fn allocate(
    inventory: &Value,
    clusters: &[Cluster],
    project: Uuid,
    id: Uuid,
    count: usize,
) -> Result<Cluster> {
    ensure!(
        !id.is_nil() && !project.is_nil() && count > 0,
        "invalid cluster, resource owner or worker count"
    );
    let mut names = BTreeSet::new();
    let mut ips = BTreeSet::new();
    let mut group = |role: &str| -> Result<Vec<Node>> {
        let mut nodes = Vec::new();
        for host in inventory[role]["hosts"]
            .as_array()
            .context("missing dedicated VKS hosts")?
        {
            let name = host.as_str().context("invalid inventory name")?;
            ensure!(
                vmotter_edge::valid_hostname(name)
                    && !name.contains('.')
                    && name != "all"
                    && name != "ungrouped"
                    && inventory.get(name).is_none()
                    && names.insert(name),
                "invalid or duplicate node name"
            );
            let ip: Ipv4Addr = inventory["_meta"]["hostvars"][name]["vks_ip"]
                .as_str()
                .context("missing private VKS address")?
                .parse()?;
            ensure!(
                (ip.is_private() || matches!(ip.octets(), [100, 64..=127, _, _])) && ips.insert(ip),
                "expected unique private or shared address"
            );
            nodes.push(Node {
                name: name.into(),
                ip,
            });
        }
        Ok(nodes)
    };
    let masters = group("vks_masters")?;
    let workers = group("vks_workers")?;
    if let Some(previous) = clusters.iter().find(|c| c.id == id) {
        ensure!(
            previous.project == project
                && previous.workers.len() == count
                && masters.contains(&previous.master)
                && previous.workers.iter().all(|w| workers.contains(w)),
            "cluster owner, size or inventory changed"
        );
        return Ok(previous.clone());
    }
    ensure!(clusters.len() < 2, "independent cluster capacity exhausted");
    let available = |node: &Node| {
        !clusters
            .iter()
            .flat_map(Cluster::nodes)
            .any(|used| node.name == used.name || node.ip == used.ip)
    };
    let master = masters
        .into_iter()
        .find(available)
        .context("no free master")?;
    let workers: Vec<_> = workers.into_iter().filter(available).take(count).collect();
    ensure!(workers.len() == count, "insufficient free workers");
    Ok(Cluster {
        id,
        reservation: Uuid::new_v4(),
        project,
        master,
        workers,
        initialized: false,
        ready: false,
    })
}

pub fn provision_cluster(
    inventory: &Path,
    state_dir: &Path,
    project: Uuid,
    id: Uuid,
    count: usize,
    playbook: Option<&Path>,
) -> Result<Value> {
    let inventory = inventory.canonicalize()?;
    let state_dir = state_dir
        .canonicalize()
        .context("provide an existing private state directory")?;
    // One operator directory coordinates allocation and retries, including interrupted plays.
    ensure!(state_dir.is_dir(), "expected a state directory");
    let lock = File::open(&state_dir)?;
    lock.try_lock()
        .context("another VKS provisioning operation is active")?;
    let state = state_dir.join("clusters.json");
    let mut clusters: Vec<Cluster> = match fs::read(&state) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let output = Command::new("ansible-inventory")
        .arg("-i")
        .arg(&inventory)
        .arg("--list")
        .output()?;
    ensure!(output.status.success(), "cannot read Ansible inventory");
    let mut cluster = allocate(
        &serde_json::from_slice(&output.stdout)?,
        &clusters,
        project,
        id,
        count,
    )?;
    let Some(playbook) = playbook else {
        return Ok(json!({"preview": true, "cluster": cluster}));
    };
    let playbook = playbook.canonicalize()?;
    ensure!(
        playbook
            .file_name()
            .is_some_and(|s| s == "vmotter-vks-cluster.yml"),
        "expected VKS bootstrap playbook"
    );
    clusters.retain(|c| c.id != id);
    let save = |current: &Cluster| -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&state_dir)?;
        let entries: Vec<_> = clusters.iter().chain([current]).collect();
        serde_json::to_writer_pretty(&mut temp, &entries)?;
        temp.as_file().sync_all()?;
        temp.persist(&state)?;
        lock.sync_all()?;
        Ok(())
    };
    cluster.ready = false;
    save(&cluster)?;
    let result = Command::new("ansible-playbook")
        .arg("-i")
        .arg(inventory)
        .arg(playbook)
        .arg("--extra-vars")
        .arg(json!({"vks": cluster}).to_string())
        .stdout(Stdio::from(std::io::stderr().as_fd().try_clone_to_owned()?))
        .status()?;
    ensure!(
        result.success(),
        "bootstrap failed, machines remain reserved for retry"
    );
    cluster.initialized = true;
    cluster.ready = true;
    save(&cluster)?;
    Ok(serde_json::to_value(cluster)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory() -> Value {
        json!({
            "vks_masters": {"hosts": ["m1","m2","m3"]},
            "vks_workers": {"hosts": ["w1","w2","w3"]},
            "_meta": {"hostvars": {
                "m1":{"vks_ip":"10.0.0.1"}, "m2":{"vks_ip":"100.64.0.1"}, "m3":{"vks_ip":"10.0.0.3"},
                "w1":{"vks_ip":"10.0.0.11"}, "w2":{"vks_ip":"10.0.0.12"}, "w3":{"vks_ip":"10.0.0.13"}
            }}
        })
    }

    #[test]
    fn failed_and_ready_reservations_both_count_against_limit() {
        let inv = inventory();
        let a = allocate(&inv, &[], Uuid::new_v4(), Uuid::new_v4(), 1).unwrap();
        let mut b = allocate(
            &inv,
            std::slice::from_ref(&a),
            Uuid::new_v4(),
            Uuid::new_v4(),
            2,
        )
        .unwrap();
        assert_ne!(a.master, b.master);
        assert!(a.nodes().all(|n| !b.nodes().any(|other| n == other)));
        b.ready = true;
        let clusters = [a, b];
        assert!(
            allocate(&inv, &clusters, Uuid::new_v4(), Uuid::new_v4(), 1)
                .unwrap_err()
                .to_string()
                .contains("capacity")
        );
    }

    #[test]
    fn retries_preserve_ownership_and_fail_on_inventory_drift() {
        let mut inv = inventory();
        let project = Uuid::new_v4();
        let id = Uuid::new_v4();
        let initial = [allocate(&inv, &[], project, id, 1).unwrap()];
        inv["vks_masters"]["hosts"] = json!(["m2", "m1"]);
        let retry = allocate(&inv, &initial, project, id, 1).unwrap();
        assert_eq!(retry.master.name, "m1");
        assert_eq!(retry.reservation, initial[0].reservation);
        assert!(allocate(&inv, &initial, Uuid::new_v4(), id, 1).is_err());
        assert!(allocate(&inv, &initial, project, id, 2).is_err());
        inv["_meta"]["hostvars"]["m1"]["vks_ip"] = json!("10.0.0.8");
        assert!(allocate(&inv, &initial, project, id, 1).is_err());
    }

    #[test]
    fn rejects_overlaps_public_ips_invalid_targets_and_shortages() {
        let mut inv = inventory();
        let check =
            |v: &Value, count| allocate(v, &[], Uuid::new_v4(), Uuid::new_v4(), count).is_err();
        assert!(check(&inv, 0) && check(&inv, 4));
        for ip in ["10.0.0.1", "127.0.0.1", "100.128.0.1", "203.0.113.1"] {
            inv["_meta"]["hostvars"]["w1"]["vks_ip"] = json!(ip);
            assert!(check(&inv, 1));
        }
        let mut inv = inventory();
        for host in ["all", "m1", "w1,*", "vks_masters"] {
            inv["vks_workers"]["hosts"] = json!([host]);
            assert!(check(&inv, 1));
        }
    }
}
