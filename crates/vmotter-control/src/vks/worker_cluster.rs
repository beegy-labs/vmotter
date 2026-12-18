use anyhow::{Context, Result, ensure};
use axum::http::uri::Authority;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const MEMBER_LABEL: &str = "vmotter.io/worker";
pub(crate) const DATA_SUBNET_LABEL: &str = "vmotter.io/vks-subnet";
pub(crate) const PLACEMENT_PROJECT_LABEL: &str = "vmotter.io.node-restriction.kubernetes.io/project";
pub(crate) const PLACEMENT_GROUP_LABEL: &str = "vmotter.io.node-restriction.kubernetes.io/worker-group";
pub(crate) const PLACEMENT_VPC_LABEL: &str = "vmotter.io.node-restriction.kubernetes.io/vpc";
pub(crate) const PLACEMENT_SUBNET_LABEL: &str = "vmotter.io.node-restriction.kubernetes.io/subnet";
const POOL_LABEL: &str = "apps.openyurt.io/nodepool";
pub(super) const DRAIN_BLOCKED: &str = "A PodDisruptionBudget is blocking worker drain";

pub(crate) fn kubernetes_command(executable: &Path, kubeconfig: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .arg("--kubeconfig")
        .arg(kubeconfig)
        .kill_on_drop(true);
    command
}

pub(crate) fn token_kubeconfig(
    endpoint: &Authority,
    tls_server_name: &str,
    ca: &str,
    user: &str,
    token: &str,
    namespace: Option<&str>,
) -> Value {
    let context_name = namespace.unwrap_or("vmotter");
    let mut context = json!({"cluster": "vmotter", "user": user});
    if let Some(namespace) = namespace {
        context["namespace"] = json!(namespace);
    }
    json!({
        "apiVersion": "v1",
        "kind": "Config",
        "current-context": context_name,
        "clusters": [{"name": "vmotter", "cluster": {
            "server": format!("https://{endpoint}"),
            "certificate-authority-data": ca,
            "tls-server-name": tls_server_name,
        }}],
        "users": [{"name": user, "user": {"token": token}}],
        "contexts": [{"name": context_name, "context": context}],
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cluster {
    kubeconfig: PathBuf,
    kubectl: PathBuf,
    pub(crate) node_pool: String,
    #[serde(default)]
    pub(crate) preferred_host: Option<String>,
    #[serde(default)]
    pub(crate) node_ip_interface: Option<String>,
    #[serde(default)]
    require_finalized_kubeadm_version: bool,
    #[serde(default)]
    join: Option<Join>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Join {
    #[serde(default)]
    kubeadm: Option<PathBuf>,
    #[serde(default)]
    admission_command: Option<PathBuf>,
    endpoint: String,
    ca_sha256: String,
    #[serde(default)]
    tailnet: Option<Tailnet>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tailnet {
    pub(crate) login_server: String,
    auth_key_command: PathBuf,
}

impl Tailnet {
    fn validate(&self) -> Result<()> {
        let server: axum::http::Uri = self
            .login_server
            .parse()
            .context("invalid tailnet login server")?;
        ensure!(
            self.auth_key_command.is_absolute()
                && server.scheme_str() == Some("https")
                && server
                    .authority()
                    .is_some_and(|authority| !authority.as_str().contains('@'))
                && server.path() == "/"
                && server.query().is_none(),
            "configure an HTTPS tailnet origin and an absolute enrollment helper path"
        );
        Ok(())
    }

    pub(crate) async fn auth_key(&self, name: &str, vm: uuid::Uuid) -> Result<String> {
        let output = timeout(
            Duration::from_secs(12),
            Command::new(&self.auth_key_command)
                .args([name, &vm.to_string()])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("tailnet enrollment helper timed out")?
        .context("could not start the tailnet enrollment helper")?;
        ensure!(output.status.success(), "tailnet enrollment helper failed");
        let key = std::str::from_utf8(&output.stdout)
            .context("tailnet enrollment helper returned invalid output")?
            .trim();
        ensure!(
            (32..=256).contains(&key.len())
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
            "tailnet enrollment helper did not return one authorization key"
        );
        Ok(key.to_owned())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Version {
    pub(crate) git_version: String,
}

pub(crate) struct Member {
    pub(crate) uid: String,
    pub(crate) ready: bool,
    pub(crate) conversion_error: Option<&'static str>,
    pub(crate) internal_ipv4: Option<Ipv4Addr>,
}

pub(crate) struct Placement<'a> {
    pub(crate) project: &'a str,
    pub(crate) group: &'a str,
    pub(crate) vpc: uuid::Uuid,
    pub(crate) subnet: uuid::Uuid,
}

impl Placement<'_> {
    fn labels(&self) -> [(&'static str, String); 4] {
        [
            (PLACEMENT_PROJECT_LABEL, self.project.to_owned()),
            (PLACEMENT_GROUP_LABEL, self.group.to_owned()),
            (PLACEMENT_VPC_LABEL, self.vpc.to_string()),
            (PLACEMENT_SUBNET_LABEL, self.subnet.to_string()),
        ]
    }

    pub(crate) fn matches(&self, labels: &Value) -> bool {
        self.labels().iter().all(|(key, value)| labels[*key] == *value)
    }
}

impl Cluster {
    pub(crate) fn kubectl_path(&self) -> &Path {
        &self.kubectl
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.kubectl.is_absolute() && self.kubeconfig.is_absolute(),
            "use absolute paths for the kubectl executable and kubeconfig"
        );
        ensure!(
            !self.node_pool.contains('.') && vmotter_edge::valid_hostname(&self.node_pool),
            "configure a valid OpenYurt NodePool name"
        );
        if let Some(interface) = &self.node_ip_interface {
            ensure!(
                interface.len() <= 15
                    && interface.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && interface
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
                "configure a valid guest network interface"
            );
        }
        if let Some(join) = &self.join {
            if let Some(tailnet) = &join.tailnet {
                tailnet.validate()?;
                ensure!(
                    self.node_ip_interface
                        .as_deref()
                        .is_none_or(|name| name == "tailscale0"),
                    "tailnet enrollment uses the tailscale0 interface"
                );
            }
            let endpoint: Authority = join
                .endpoint
                .parse()
                .context("invalid Kubernetes API endpoint")?;
            ensure!(
                matches!((&join.kubeadm, &join.admission_command),
                    (Some(path), None) | (None, Some(path)) if path.is_absolute())
                    && endpoint.port_u16().is_some()
                    && !join.endpoint.contains('@'),
                "configure one absolute Kubernetes admission helper or kubeadm path, and a Kubernetes host:port"
            );
            ensure!(
                join.ca_sha256.len() == 64 && join.ca_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "set the Kubernetes CA public key SHA-256 hash"
            );
        }
        Ok(())
    }

    pub(crate) fn has_authority(&self) -> bool {
        self.join
            .as_ref()
            .is_some_and(|join| join.admission_command.is_some())
    }

    pub(crate) fn api_host(&self) -> Option<&str> {
        self.join.as_ref()?.endpoint.rsplit_once(':').map(|(host, _)| host)
    }

    pub(crate) fn join_ca_sha256(&self) -> Option<&str> {
        self.join.as_ref().map(|join| join.ca_sha256.as_str())
    }

    pub(crate) fn can_join(&self) -> bool {
        self.join.is_some()
    }

    pub(crate) fn tailnet(&self) -> Option<&Tailnet> {
        self.join.as_ref()?.tailnet.as_ref()
    }

    async fn admission(
        &self,
        operation: &str,
        name: &str,
        vm: uuid::Uuid,
        uid: Option<&str>,
        seconds: u64,
    ) -> Result<Option<Vec<u8>>> {
        let Some(path) = self
            .join
            .as_ref()
            .and_then(|join| join.admission_command.as_ref())
        else {
            return Ok(None);
        };
        let mut command = Command::new(path);
        command.args([operation, name, &vm.to_string()]);
        if let Some(uid) = uid {
            command.arg(uid);
        }
        let output = timeout(
            Duration::from_secs(seconds),
            command.kill_on_drop(true).output(),
        )
        .await
        .with_context(|| format!("Kubernetes worker {operation} timed out"))?
        .with_context(|| format!("start Kubernetes worker {operation}"))?;
        if operation == "drain" && output.status.code() == Some(75) {
            anyhow::bail!(DRAIN_BLOCKED);
        }
        ensure!(
            output.status.success(),
            "Kubernetes worker {operation} failed"
        );
        Ok(Some(output.stdout))
    }

    pub(crate) async fn authority_report(&self, action: &str) -> Result<Value> {
        let path = self
            .join
            .as_ref()
            .and_then(|join| join.admission_command.as_ref())
            .context("worker authority missing")?;
        let output = timeout(
            Duration::from_secs(28),
            Command::new(path).arg(action).kill_on_drop(true).output(),
        )
        .await??;
        ensure!(
            output.status.success(),
            "worker authority report unavailable"
        );
        serde_json::from_slice(&output.stdout).context("invalid authority report")
    }

    pub(crate) async fn reader_config(&self, edge: &str) -> Result<Value> {
        let endpoint = self
            .join
            .as_ref()
            .context("cluster endpoint missing")?
            .endpoint
            .parse::<Authority>()?;
        let address = edge.parse::<Authority>()?;
        ensure!(
            address.port_u16().is_some() && vmotter_edge::valid_hostname(address.host()),
            "invalid edge endpoint"
        );
        let data = self.authority_report("kubeconfig").await?;
        let invalid = "invalid reader credentials";
        let token = data["token"].as_str().context(invalid)?;
        let ca = data["ca"].as_str().context(invalid)?;
        Ok(token_kubeconfig(
            &address,
            endpoint.host(),
            ca,
            "reader",
            token,
            None,
        ))
    }

    pub(crate) async fn prepare_worker(&self, name: &str, vm: uuid::Uuid) -> Result<()> {
        self.admission("prepare", name, vm, None, 25).await?;
        Ok(())
    }

    async fn run(&self, executable: &Path, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = kubernetes_command(executable, &self.kubeconfig);
        command.args(args);
        let output = timeout(Duration::from_secs(12), command.output())
            .await
            .context("Kubernetes request timed out")?
            .context("start Kubernetes client")?;
        // kubeadm errors can contain the bootstrap credential.
        ensure!(output.status.success(), "Kubernetes request failed");
        Ok(output.stdout)
    }

    async fn kubectl(&self, args: &[&str]) -> Result<Vec<u8>> {
        let arguments = ["--request-timeout=5s"]
            .into_iter()
            .chain(args.iter().copied())
            .collect::<Vec<_>>();
        self.run(&self.kubectl, &arguments).await
    }

    pub(crate) async fn visible_worker(
        &self,
        name: &str,
        uid: &str,
        vm: &str,
    ) -> Result<Option<Value>> {
        ensure!(
            name.starts_with("w-") && vmotter_edge::valid_hostname(name),
            "invalid worker"
        );
        let output = self
            .kubectl(&["get", "node", name, "--ignore-not-found", "-o", "json"])
            .await?;
        if output.is_empty() {
            return Ok(None);
        }
        let mut node: Value = serde_json::from_slice(&output)?;
        let labels = &node["metadata"]["labels"];
        if node["metadata"]["name"] != name
            || node["metadata"]["uid"] != uid
            || labels[MEMBER_LABEL] != vm
            || labels[POOL_LABEL] != self.node_pool
            || labels
                .get("node-role.kubernetes.io/control-plane")
                .is_some()
            || labels.get("node-role.kubernetes.io/master").is_some()
        {
            return Ok(None);
        }
        if let Some(meta) = node["metadata"].as_object_mut() {
            meta.remove("annotations");
            meta.remove("managedFields");
        }
        Ok(Some(node))
    }

    pub(crate) async fn version(&self) -> Result<Version> {
        serde_json::from_slice(&self.kubectl(&["get", "--raw=/version"]).await?)
            .context("read Kubernetes API version")
    }

    pub(crate) async fn control_plane_finalized(&self, version: &Version) -> Result<bool> {
        if !self.require_finalized_kubeadm_version {
            return Ok(true);
        }
        let output = self
            .kubectl(&[
                "get",
                "configmap",
                "kubeadm-config",
                "-n",
                "kube-system",
                "-o",
                "json",
            ])
            .await
            .context("read the finalized kubeadm control plane version")?;
        let config: Value = serde_json::from_slice(&output)?;
        let finalized = config["data"]["ClusterConfiguration"]
            .as_str()
            .and_then(kubeadm_configuration_version)
            .context("kubeadm cluster configuration is missing its Kubernetes version")?;
        Ok(finalized == version.git_version)
    }

    pub(crate) async fn check_pool(&self) -> Result<()> {
        let result = self
            .kubectl(&[
                "get",
                "nodepools.apps.openyurt.io",
                &self.node_pool,
                "-o",
                "json",
            ])
            .await
            .context("verify OpenYurt NodePool")?;
        let pool: Value = serde_json::from_slice(&result).context("decode OpenYurt NodePool")?;
        ensure!(
            pool["spec"]["type"] == "Edge",
            "the Kubernetes worker group requires an Edge NodePool"
        );
        Ok(())
    }

    pub(crate) async fn management_peer_addresses(&self) -> Result<std::collections::BTreeSet<Ipv4Addr>> {
        let output = self.kubectl(&["get", "nodes", "-o", "json"]).await?;
        let nodes: Value = serde_json::from_slice(&output).context("read Kubernetes Node addresses")?;
        Ok(nodes["items"].as_array().context("missing Kubernetes Nodes")?.iter()
            .filter(|node| node["metadata"]["deletionTimestamp"].is_null())
            .flat_map(node_internal_ipv4s)
            .collect())
    }

    pub(crate) async fn member(
        &self,
        name: &str,
        vm: uuid::Uuid,
        previous_uid: Option<&str>,
    ) -> Result<Option<Member>> {
        self.group_member(name, vm, previous_uid, None).await
    }

    pub(crate) async fn group_member(
        &self,
        name: &str,
        vm: uuid::Uuid,
        previous_uid: Option<&str>,
        group: Option<&str>,
    ) -> Result<Option<Member>> {
        let output = self
            .kubectl(&["get", "node", name, "--ignore-not-found", "-o", "json"])
            .await?;
        if output.is_empty() {
            ensure!(previous_uid.is_none(), "registered worker Node disappeared");
            return Ok(None);
        }
        let node: Value = serde_json::from_slice(&output).context("decode Kubernetes Node")?;
        let labels = &node["metadata"]["labels"];
        let expected = vm.to_string();
        ensure!(
            labels[MEMBER_LABEL].as_str() == Some(expected.as_str())
                && labels
                    .get("node-role.kubernetes.io/control-plane")
                    .is_none()
                && labels.get("node-role.kubernetes.io/master").is_none(),
            "Kubernetes Node identity does not match the managed worker"
        );
        let uid = node["metadata"]["uid"]
            .as_str()
            .context("missing Kubernetes Node UID")?;
        ensure!(
            previous_uid.is_none_or(|expected| expected == uid),
            "managed worker Node UID changed"
        );
        let assigned_pool = labels[POOL_LABEL].as_str();
        ensure!(
            assigned_pool.is_none_or(|name| name == self.node_pool),
            "worker belongs to a different OpenYurt NodePool"
        );
        let in_pool = assigned_pool.is_some();
        let group_label = "vmotter.io/worker-group";
        let assigned = labels[group_label].as_str();
        ensure!(
            group.is_none() || assigned.is_none() || assigned == group,
            "worker belongs to another group"
        );
        if !in_pool || (group.is_some() && assigned.is_none()) {
            let resource_version = node["metadata"]["resourceVersion"]
                .as_str()
                .context("missing Kubernetes Node resource version")?;
            let pool_label = format!("{POOL_LABEL}={}", self.node_pool);
            let mut args = vec![
                "label",
                "node",
                name,
                &pool_label,
                "--overwrite",
                "--resource-version",
                resource_version,
            ];
            let label = group.map(|value| format!("{group_label}={value}"));
            if let Some(label) = &label {
                args.insert(4, label);
            }
            self.kubectl(&args).await?;
        }
        let conditions = node["status"]["conditions"].as_array();
        let conversion_error = conditions.is_some_and(|conditions| {
            conditions.iter().any(|condition| {
                condition["type"] == "YurtNodeConversionFailed" && condition["status"] == "True"
            })
        }).then_some("OpenYurt node conversion failed. Check the node-servant job and YurtHub permissions.");
        let ready = in_pool
            && labels["openyurt.io/is-edge-worker"] == "true"
            && node["spec"]["unschedulable"] != true
            && conversion_error.is_none()
            && conditions.is_some_and(|conditions| {
                conditions.iter().any(|condition| {
                    condition["type"] == "Ready" && condition["status"] == "True"
                })
            });
        Ok(Some(Member {
            uid: uid.to_owned(),
            ready,
            conversion_error,
            internal_ipv4: node_internal_ipv4(&node),
        }))
    }

    pub(crate) async fn confirm_placement(
        &self, name: &str, vm: uuid::Uuid, member: &Member, placement: &Placement<'_>, allow_patch: bool,
    ) -> Result<bool> {
        let output = self.kubectl(&["get", "node", name, "-o", "json"]).await?;
        let node: Value = serde_json::from_slice(&output).context("decode Kubernetes Node placement")?;
        let labels = &node["metadata"]["labels"];
        ensure!(
            node["metadata"]["uid"] == member.uid && node["metadata"]["deletionTimestamp"].is_null()
                && labels[MEMBER_LABEL] == vm.to_string()
                && labels["vmotter.io/worker-group"] == placement.group
                && labels[DATA_SUBNET_LABEL] == placement.subnet.to_string()
                && labels[POOL_LABEL] == self.node_pool
                && labels.get("node-role.kubernetes.io/control-plane").is_none()
                && labels.get("node-role.kubernetes.io/master").is_none()
                && member.internal_ipv4.is_some() && node_internal_ipv4(&node) == member.internal_ipv4,
            "the Node identity or placement changed before verification"
        );
        if placement.matches(labels) { return Ok(true); }
        let expected = placement.labels();
        ensure!(expected.iter().all(|(key,value)| labels.get(key).is_none_or(|actual| actual == value)),
            "the Node has conflicting protected placement labels");
        if !allow_patch { return Ok(false); }
        let version = node["metadata"]["resourceVersion"].as_str().context("missing Kubernetes Node resource version")?;
        let entries = expected.map(|(key, value)| format!("{key}={value}"));
        self.kubectl(&["label", "node", name, &entries[0], &entries[1], &entries[2], &entries[3], "--overwrite",
            "--resource-version", version]).await?;
        Ok(false)
    }

    pub(crate) async fn drain(&self, name: &str, vm: uuid::Uuid, uid: &str) -> Result<()> {
        self.ensure_no_local_volumes(name, uid).await?;
        if self
            .admission("drain", name, vm, Some(uid), 68)
            .await?
            .is_some()
        {
            return self.ensure_no_local_volumes(name, uid).await;
        }
        let output = self.kubectl(&["cordon", name]).await;
        output.context("cordon the previous worker")?;
        let mut command = kubernetes_command(&self.kubectl, &self.kubeconfig);
        command.args([
            "drain",
            name,
            "--ignore-daemonsets",
            "--delete-emptydir-data",
            "--timeout=55s",
        ]);
        let result = timeout(Duration::from_secs(60), command.output())
            .await
            .context("waiting for Pods to move off the previous worker")?
            .context("run kubectl drain")?;
        if !result.status.success()
            && String::from_utf8_lossy(&result.stderr)
                .contains("would violate the pod's disruption budget")
        {
            anyhow::bail!(DRAIN_BLOCKED);
        }
        ensure!(
            result.status.success(),
            "waiting for Pod eviction on the previous worker"
        );
        self.ensure_no_local_volumes(name, uid).await
    }

    pub(crate) async fn ensure_no_local_volumes(&self, name: &str, uid: &str) -> Result<()> {
        let raw = self.kubectl(&["get", "node", name, "-o", "json"]).await?;
        let node: Value =
            serde_json::from_slice(&raw).context("read the previous Kubernetes Node")?;
        ensure!(
            node["metadata"]["uid"].as_str() == Some(uid),
            "previous worker Node identity changed"
        );
        self.check_local_volume_affinity(name, node["metadata"]["labels"]["kubernetes.io/hostname"].as_str()).await
    }

    pub(crate) async fn ensure_missing_worker_unused(&self, name: &str) -> Result<()> {
        // With no Node object, the hostname label is unknown. Treat ambiguous PV affinity as local.
        self.check_local_volume_affinity(name, None).await?;
        let selector = format!("spec.nodeName={name}");
        let output = self.kubectl(&["get", "pods", "-A", "--field-selector", &selector, "-o", "json"]).await?;
        let pods: Value = serde_json::from_slice(&output)?;
        ensure!(
            pods["items"].as_array().context("missing affected Pod list")?.iter()
                .all(|pod| matches!(pod["status"]["phase"].as_str(), Some("Succeeded" | "Failed"))),
            "Pods still reference the missing Kubernetes Node"
        );
        Ok(())
    }

    async fn check_local_volume_affinity(&self, name: &str, hostname: Option<&str>) -> Result<()> {
        let output = self
            .kubectl(&["get", "persistentvolumes", "-o", "json"])
            .await?;
        let volumes: Value =
            serde_json::from_slice(&output).context("read Kubernetes persistent volumes")?;
        let volumes = volumes["items"]
            .as_array()
            .context("missing persistent volume list")?;
        if let Some(volume) = volumes.iter().find(|volume| {
            local_volume_on_node(volume, name, hostname)
        }) {
            let name = volume["metadata"]["name"].as_str().unwrap_or("unknown");
            anyhow::bail!("Waiting for local volume data migration: {name}");
        }
        Ok(())
    }

    pub(crate) async fn retirement_node_uid(
        &self, name: &str, vm: uuid::Uuid, recorded_uid: Option<&str>, group: &str,
    ) -> Result<Option<String>> {
        let output = self.kubectl(&["get", "node", name, "--ignore-not-found", "-o", "json"]).await?;
        if output.is_empty() {
            return Ok(None);
        }
        let node: Value = serde_json::from_slice(&output).context("read worker Node for cleanup")?;
        let labels = &node["metadata"]["labels"];
        let uid = node["metadata"]["uid"].as_str().context("missing Kubernetes Node UID")?;
        ensure!(
            labels[MEMBER_LABEL].as_str() == Some(vm.to_string().as_str())
                && labels["vmotter.io/worker-group"].as_str() == Some(group)
                && labels[POOL_LABEL].as_str() == Some(self.node_pool.as_str())
                && labels.get("node-role.kubernetes.io/control-plane").is_none()
                && labels.get("node-role.kubernetes.io/master").is_none()
                && recorded_uid.is_none_or(|expected| expected == uid),
            "Kubernetes Node identity does not match the managed worker"
        );
        Ok(Some(uid.to_owned()))
    }

    pub(crate) async fn remove_node(&self, name: &str, vm: uuid::Uuid, uid: &str) -> Result<()> {
        if self
            .admission("retire", name, vm, Some(uid), 40)
            .await?
            .is_some()
        {
            return Ok(());
        }
        ensure!(
            vmotter_edge::valid_hostname(name),
            "invalid worker Node name"
        );
        let output = self
            .kubectl(&["get", "node", name, "--ignore-not-found", "-o", "json"])
            .await?;
        if output.is_empty() {
            return Ok(());
        }
        let node: Value = serde_json::from_slice(&output)?;
        ensure!(
            node["metadata"]["uid"].as_str() == Some(uid),
            "previous worker Node identity changed"
        );
        let mut child = kubernetes_command(&self.kubectl, &self.kubeconfig)
            .args([
                "--request-timeout=5s",
                "delete",
                "--raw",
                &format!("/api/v1/nodes/{name}"),
                "-f",
                "-",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let options = serde_json::to_vec(&json!({
            "apiVersion": "v1", "kind": "DeleteOptions", "preconditions": { "uid": uid },
        }))?;
        let mut stdin = child.stdin.take().context("open Node deletion input")?;
        timeout(Duration::from_secs(10), async {
            stdin.write_all(&options).await?;
            drop(stdin);
            ensure!(
                child.wait().await?.success(),
                "could not remove the previous Kubernetes Node"
            );
            Ok(())
        })
        .await
        .context("Kubernetes Node cleanup timed out")?
    }

    pub(crate) async fn join_config(
        &self,
        name: &str,
        vm: uuid::Uuid,
        node_ip: Option<Ipv4Addr>,
        data_subnet: Option<uuid::Uuid>,
    ) -> Result<Vec<u8>> {
        let join = self
            .join
            .as_ref()
            .context("worker bootstrap is not configured")?;
        let output = if let Some(token) = self.admission("token", name, vm, None, 20).await? {
            token
        } else {
            self.run(
                join.kubeadm
                    .as_ref()
                    .context("worker bootstrap executable is missing")?,
                &["token", "create", "--ttl", "10m"],
            )
            .await
            .context("create short-lived Kubernetes bootstrap token")?
        };
        let token = std::str::from_utf8(&output)
            .context("invalid kubeadm token response")?
            .trim();
        ensure!(
            token.split_once('.').is_some_and(|(id, secret)| {
                id.len() == 6
                    && secret.len() == 16
                    && id
                        .bytes()
                        .chain(secret.bytes())
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }),
            "kubeadm returned an invalid token"
        );
        let mut labels = format!("{MEMBER_LABEL}={vm}");
        if let Some(subnet) = data_subnet {
            labels.push_str(&format!(",{DATA_SUBNET_LABEL}={subnet}"));
        }
        let mut kubelet_args = vec![json!({ "name": "node-labels", "value": labels })];
        if let Some(ip) = node_ip {
            kubelet_args.push(json!({ "name": "node-ip", "value": ip.to_string() }));
        }
        Ok(serde_json::to_vec(&json!({
            "apiVersion": "kubeadm.k8s.io/v1beta4",
            "kind": "JoinConfiguration",
            "discovery": { "bootstrapToken": {
                "apiServerEndpoint": join.endpoint,
                "token": token,
                "caCertHashes": [format!("sha256:{}", join.ca_sha256)],
            }},
            "nodeRegistration": {
                "name": name,
                "criSocket": "unix:///var/run/containerd/containerd.sock",
                "kubeletExtraArgs": kubelet_args
            }
        }))?)
    }
}

fn node_internal_ipv4s(node: &Value) -> impl Iterator<Item = Ipv4Addr> + '_ {
    node["status"]["addresses"].as_array().into_iter().flatten()
        .filter(|entry| entry["type"] == "InternalIP")
        .filter_map(|entry| entry["address"].as_str()?.parse::<Ipv4Addr>().ok())
}

fn node_internal_ipv4(node: &Value) -> Option<Ipv4Addr> {
    let mut addresses = node_internal_ipv4s(node);
    let first = addresses.next()?;
    addresses.next().is_none().then_some(first)
}

fn kubeadm_configuration_version(configuration: &str) -> Option<&str> {
    configuration
        .lines()
        .find_map(|line| line.strip_prefix("kubernetesVersion:"))
        .map(|version| version.trim().trim_matches(['\'', '"']))
        .filter(|version| !version.is_empty())
}

fn local_volume_on_node(volume: &Value, node: &str, hostname: Option<&str>) -> bool {
    let spec = &volume["spec"];
    if spec.get("local").is_none() && spec.get("hostPath").is_none() {
        return false;
    }
    let annotations = &volume["metadata"]["annotations"];
    for key in [
        "local.path.provisioner/selected-node",
        "volume.kubernetes.io/selected-node",
    ] {
        if let Some(selected) = annotations[key].as_str() {
            return selected == node;
        }
    }
    // Unknown or broad affinity cannot rule out a dependency on this worker.
    spec["nodeAffinity"]["required"]["nodeSelectorTerms"]
        .as_array()
        .filter(|terms| !terms.is_empty())
        .is_none_or(|terms| {
            terms.iter().any(|term| {
                for (field, key, expected) in [
                    ("matchExpressions", "kubernetes.io/hostname", hostname),
                    ("matchFields", "metadata.name", Some(node)),
                ] {
                    if let Some(expressions) = term[field].as_array() {
                        for expression in expressions {
                            if expression["key"] == key
                                && expression["operator"] == "In"
                                && let Some(values) = expression["values"].as_array()
                                && expected.is_some_and(|expected| {
                                    !values.iter().any(|value| value == expected)
                                })
                            {
                                return false;
                            }
                        }
                    }
                }
                true
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    use uuid::Uuid;

    fn executable(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[tokio::test]
    async fn protected_placement_requires_a_current_identity_and_observed_labels() {
        let dir = tempfile::tempdir().unwrap();
        let vm = Uuid::new_v4();
        let subnet = Uuid::new_v4();
        let member = Member { uid: Uuid::new_v4().to_string(), ready: true, conversion_error: None, internal_ipv4: Some("192.0.2.10".parse().unwrap()) };
        let placement = Placement { project: "project-a", group: "group-a", vpc: Uuid::new_v4(), subnet };
        let mut node = json!({
            "metadata": {"uid": member.uid, "resourceVersion": "41", "labels": {
                (MEMBER_LABEL):vm, (DATA_SUBNET_LABEL):subnet, (POOL_LABEL):"test", "vmotter.io/worker-group":"group-a"
            }},
            "status":{"addresses":[{"type":"InternalIP","address":"192.0.2.10"}]}
        });
        let kubeconfig = dir.path().join("node.json");
        let updates = dir.path().join("updates");
        fs::write(&kubeconfig, node.to_string()).unwrap();
        let kubectl = executable(dir.path(), "kubectl", &format!(
            "case \" $* \" in\n*' get node '*) cat '{}' ;;\n*' label node '*) printf '%s\\n' \"$*\" >> '{}' ;;\n*) exit 1 ;;\nesac",
            kubeconfig.display(), updates.display()
        ));
        let cluster = Cluster {
            kubeconfig, kubectl, node_pool: "test".into(), preferred_host: None,
            node_ip_interface: None, require_finalized_kubeadm_version: false, join: None,
        };
        assert!(!cluster.confirm_placement("worker",vm,&member,&placement,false).await.unwrap());
        assert!(!updates.exists());
        assert!(!cluster.confirm_placement("worker",vm,&member,&placement,true).await.unwrap());
        let update = fs::read_to_string(&updates).unwrap();
        assert!(update.contains("--resource-version 41"));
        for (key, value) in placement.labels() {
            assert!(update.contains(&format!("{key}={value}")));
            node["metadata"]["labels"][key] = json!(value);
        }
        fs::write(&cluster.kubeconfig,node.to_string()).unwrap();
        assert!(cluster.confirm_placement("worker",vm,&member,&placement,false).await.unwrap());
        node["metadata"]["labels"][PLACEMENT_PROJECT_LABEL] = json!("other");
        fs::write(&cluster.kubeconfig,node.to_string()).unwrap();
        assert!(cluster.confirm_placement("worker",vm,&member,&placement,true).await.is_err());
        node["metadata"]["uid"] = json!(Uuid::new_v4());
        fs::write(&cluster.kubeconfig,node.to_string()).unwrap();
        assert!(cluster.confirm_placement("worker",vm,&member,&placement,true).await.is_err());
        assert_eq!(fs::read_to_string(&updates).unwrap(),update);
    }

    #[tokio::test]
    async fn tailnet_enrollment_validates_the_origin_and_accepts_only_one_key() {
        let dir = tempfile::tempdir().unwrap();
        let vm = Uuid::new_v4();
        let key = "a".repeat(48);
        let helper = executable(
            dir.path(),
            "enrollment",
            &format!(
                "test \"$1\" = 'worker-example' && test \"$2\" = '{vm}' || exit 1\nprintf '%s\\n' '{key}'"
            ),
        );
        let mut tailnet = Tailnet {
            login_server: "https://vpn.example.test".into(),
            auth_key_command: helper,
        };
        assert!(tailnet.validate().is_ok());
        assert_eq!(tailnet.auth_key("worker-example", vm).await.unwrap(), key);
        assert!(
            tailnet
                .auth_key("worker-example", Uuid::new_v4())
                .await
                .is_err()
        );

        tailnet.login_server = "https://vpn.example.test/enroll".into();
        assert!(tailnet.validate().is_err());
        tailnet.auth_key_command =
            executable(dir.path(), "bad", "printf 'unexpected diagnostic and key'");
        assert!(tailnet.auth_key("worker-example", vm).await.is_err());
    }

    #[test]
    fn local_volume_guard_blocks_bound_and_ambiguous_local_disks() {
        let local = json!({"spec": {"local": {"path": "/data"}}});
        let owned = json!({
            "spec": {"hostPath":{"path":"/data"}},
            "metadata":{"annotations":{"local.path.provisioner/selected-node":"worker-a"}}
        });
        let other = json!({"spec": {
            "local":{"path":"/data"},
            "nodeAffinity":{"required":{"nodeSelectorTerms":[{"matchExpressions":[
                {"key":"kubernetes.io/hostname","operator":"In","values":["worker-b"]}
            ]}]}}
        }});
        assert!(local_volume_on_node(&owned, "worker-a", None));
        assert!(local_volume_on_node(&local, "worker-a", None));
        assert!(!local_volume_on_node(&other, "worker-a", Some("worker-a")));
        assert!(!local_volume_on_node(
            &json!({"spec":{"nfs":{}}}),
            "worker-a",
            None
        ));
    }

    #[tokio::test]
    async fn bootstrap_uses_ca_pinning_and_the_selected_node_ip() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            kubeconfig: dir.path().join("config"),
            kubectl: dir.path().join("kubectl"),
            node_pool: "edge".to_owned(),
            preferred_host: None,
            node_ip_interface: Some("tailscale0".to_owned()),
            require_finalized_kubeadm_version: false,
            join: Some(Join {
                kubeadm: Some(executable(
                    dir.path(),
                    "kubeadm",
                    "test \"$3 $4 $5 $6\" = 'token create --ttl 10m' || exit 1\nprintf 'abcdef.0123456789abcdef\\n'",
                )),
                admission_command: None,
                endpoint: "api.example.test:6443".to_owned(),
                ca_sha256: "a".repeat(64),
                tailnet: None,
            }),
        };
        let vm = Uuid::new_v4();
        let subnet = Uuid::new_v4();
        let config: Value = serde_json::from_slice(
            &cluster
                .join_config("worker-example", vm, Some("100.64.1.2".parse().unwrap()), Some(subnet))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(config["nodeRegistration"]["name"], "worker-example");
        assert_eq!(
            config["nodeRegistration"]["kubeletExtraArgs"][0]["value"],
            format!("{MEMBER_LABEL}={vm},{DATA_SUBNET_LABEL}={subnet}")
        );
        assert_eq!(
            config["nodeRegistration"]["kubeletExtraArgs"][1]["value"],
            "100.64.1.2"
        );
        assert_eq!(
            config["discovery"]["bootstrapToken"]["caCertHashes"][0],
            format!("sha256:{}", "a".repeat(64))
        );
    }

    #[tokio::test]
    async fn admission_helper_receives_the_worker_identity_and_operation() {
        let dir = tempfile::tempdir().unwrap();
        let vm = Uuid::new_v4();
        let helper = executable(
            dir.path(),
            "admission",
            &format!(
                "test \"$2 $3\" = 'worker-example {vm}' || exit 1\ncase \"$1\" in prepare) ;; token) printf 'abcdef.0123456789abcdef\\n' ;; *) exit 1 ;; esac"
            ),
        );
        let cluster = Cluster {
            kubectl: dir.path().join("kubectl"),
            kubeconfig: dir.path().join("kubeconfig"),
            node_pool: "edge".to_owned(),
            preferred_host: None,
            node_ip_interface: None,
            require_finalized_kubeadm_version: false,
            join: Some(Join {
                kubeadm: None,
                admission_command: Some(helper),
                endpoint: "api.example.test:6443".to_owned(),
                ca_sha256: "a".repeat(64),
                tailnet: None,
            }),
        };
        cluster.validate().unwrap();
        cluster.prepare_worker("worker-example", vm).await.unwrap();
        assert!(cluster.prepare_worker("wrong-worker", vm).await.is_err());
        let config: Value = serde_json::from_slice(
            &cluster
                .join_config("worker-example", vm, None, None)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["discovery"]["bootstrapToken"]["token"],
            "abcdef.0123456789abcdef"
        );
    }

    #[tokio::test]
    async fn retirement_checks_the_node_uid_vm_and_group() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            kubeconfig: dir.path().join("node.json"),
            kubectl: executable(dir.path(), "kubectl", "cat \"$2\""),
            node_pool: "edge".into(),
            preferred_host: None,
            node_ip_interface: None,
            require_finalized_kubeadm_version: false,
            join: None,
        };
        let vm = Uuid::new_v4();
        let mut node = json!({"metadata":{"uid":"original","labels":{
            (MEMBER_LABEL):vm, (POOL_LABEL):"edge", "vmotter.io/worker-group":"group-a"
        }}});
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        assert_eq!(cluster.retirement_node_uid("worker", vm, Some("original"), "group-a").await.unwrap().as_deref(), Some("original"));
        assert!(cluster.retirement_node_uid("worker", vm, Some("replacement"), "group-a").await.is_err());
        assert!(cluster.retirement_node_uid("worker", vm, None, "group-b").await.is_err());
        assert!(cluster.retirement_node_uid("worker", Uuid::new_v4(), None, "group-a").await.is_err());
        node["metadata"]["labels"]["node-role.kubernetes.io/control-plane"] = json!("");
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        assert!(cluster.retirement_node_uid("worker", vm, Some("original"), "group-a").await.is_err());
        fs::write(&cluster.kubeconfig, "").unwrap();
        assert!(cluster.retirement_node_uid("worker", vm, Some("original"), "group-a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn readiness_requires_edge_conversion_and_the_original_node_identity() {
        let dir = tempfile::tempdir().unwrap();
        let kubectl = executable(dir.path(), "kubectl", "cat \"$2\"");
        let cluster = Cluster {
            kubeconfig: dir.path().join("node.json"),
            kubectl,
            node_pool: "edge".to_owned(),
            preferred_host: None,
            node_ip_interface: None,
            require_finalized_kubeadm_version: false,
            join: None,
        };
        let vm = Uuid::new_v4();
        let mut node = json!({
            "metadata": {"uid": "original", "labels": { MEMBER_LABEL: vm.to_string(), POOL_LABEL: "edge" }},
            "status": {"conditions": [{"type": "Ready", "status": "True"}]},
        });
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        assert!(
            !cluster
                .member("worker-example", vm, None)
                .await
                .unwrap()
                .unwrap()
                .ready
        );
        node["metadata"]["labels"]["openyurt.io/is-edge-worker"] = json!("true");
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        assert!(
            cluster
                .member("worker-example", vm, Some("original"))
                .await
                .unwrap()
                .unwrap()
                .ready
        );
        let conditions = node["status"]["conditions"].clone();
        node["status"]["conditions"].as_array_mut().unwrap().push(json!({
            "type": "YurtNodeConversionFailed", "status": "True", "reason": "ConvertFailed",
            "message": "backend detail should not appear in Console"
        }));
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        let failed = cluster.member("worker-example", vm, Some("original")).await.unwrap().unwrap();
        assert!(!failed.ready);
        assert_eq!(failed.uid, "original");
        assert_eq!(
            failed.conversion_error,
            Some("OpenYurt node conversion failed. Check the node-servant job and YurtHub permissions.")
        );
        node["status"]["conditions"] = conditions;
        node["status"]["addresses"] = json!([
            {"type": "ExternalIP", "address": "192.0.2.5"},
            {"type": "InternalIP", "address": "fd00::20"},
            {"type": "InternalIP", "address": "172.31.246.13"}
        ]);
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        let member = cluster.member("worker-example", vm, None).await.unwrap().unwrap();
        assert_eq!(member.internal_ipv4, Some("172.31.246.13".parse().unwrap()));
        node["status"]["addresses"].as_array_mut().unwrap()
            .push(json!({"type": "InternalIP", "address": "172.30.7.10"}));
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        let member = cluster.member("worker-example", vm, None).await.unwrap().unwrap();
        assert_eq!(member.internal_ipv4, None);
        node["spec"] = json!({"unschedulable": true});
        fs::write(&cluster.kubeconfig, node.to_string()).unwrap();
        assert!(
            !cluster
                .member("worker-example", vm, Some("original"))
                .await
                .unwrap()
                .unwrap()
                .ready
        );
        assert!(
            cluster
                .member("worker-example", vm, Some("different"))
                .await
                .is_err()
        );
        assert!(
            cluster
                .member("worker-example", Uuid::new_v4(), None)
                .await
                .is_err()
        );
    }
}
