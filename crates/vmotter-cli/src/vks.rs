use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf, time::Duration};
use uuid::Uuid;

#[derive(Args)]
pub(crate) struct ManagedVks {
    /// HTTPS origin of VMOtter Console
    #[arg(long)]
    console: String,
    /// VMOtter account username
    #[arg(long)]
    username: String,
    #[command(subcommand)]
    command: Action,
}

#[derive(Args)]
struct NodeProfile {
    #[arg(long)]
    release: String,
    #[arg(long)]
    template: Uuid,
    #[arg(long)]
    template_revision: i32,
    #[arg(long)]
    request_id: Uuid,
}

#[derive(Subcommand)]
enum Action {
    /// List approved locations and Kubernetes versions
    Options,
    /// List managed clusters accessible to this account
    List,
    /// Read a cluster's current status, nodes, and operation history
    Status { cluster: Uuid },
    /// Request a cluster, or replay the same request with the same key
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        region: Uuid,
        #[arg(long)]
        vpc: Uuid,
        #[arg(long)]
        zone: Uuid,
        #[arg(long)]
        version: String,
        #[arg(long)]
        request_id: Uuid,
    },
    /// Retry a blocked preflight after correcting the reported problem
    Retry {
        cluster: Uuid,
        #[arg(long)]
        operation: Uuid,
        #[arg(long)]
        generation: i64,
        #[arg(long)]
        failed_attempt: i32,
    },
    /// Schedule an approved Kubernetes patch or one-minor upgrade
    Patch {
        cluster: Uuid,
        #[arg(long)]
        version: String,
        /// Earliest maintenance time as Unix seconds
        #[arg(long)]
        run_at: i64,
        #[arg(long)]
        request_id: Uuid,
    },
    /// List nodes and the exact node IDs affected by each available update
    Nodes { cluster: Uuid },
    /// List approved node profiles and subnets for a cluster
    NodeOptions { cluster: Uuid },
    /// Add nodes once per request ID
    AddNodes {
        cluster: Uuid,
        #[arg(long)]
        subnet: Uuid,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(i32).range(1..))]
        count: i32,
        #[command(flatten)]
        profile: NodeProfile,
    },
    /// Drain and remove the selected node
    RemoveNode { cluster: Uuid, node: Uuid },
    /// Replace the exact set of nodes listed by the nodes command
    UpdateNodes {
        cluster: Uuid,
        #[arg(long, value_delimiter = ',', required = true)]
        nodes: Vec<Uuid>,
        #[arg(long)]
        revision: i64,
        #[command(flatten)]
        profile: NodeProfile,
    },
    /// Cancel a pending node update before its next replacement
    CancelNodeUpdate { cluster: Uuid, operation: Uuid },
    #[command(hide = true)]
    Rollout {
        cluster: Uuid,
        group: String,
        #[arg(long)]
        group_id: Uuid,
        #[arg(long)]
        revision: i64,
        #[command(flatten)]
        profile: NodeProfile,
    },
    /// List your currently recorded kubeconfig credentials
    Credentials { cluster: Uuid },
    /// Revoke a previously issued kubeconfig credential
    Revoke { cluster: Uuid, credential: Uuid },
    /// Write a short-lived kubeconfig to a new local file
    Kubeconfig {
        cluster: Uuid,
        #[arg(long)]
        output: PathBuf,
    },
}

impl ManagedVks {
    pub(crate) fn run(self) -> Result<Value> {
        let console = self.console.trim_end_matches('/');
        let uri: ureq::http::Uri = console.parse().context("invalid Console origin")?;
        ensure!(
            uri.scheme_str() == Some("https")
                && uri.path_and_query().is_none_or(|path| path.as_str() == "/")
                && uri
                    .authority()
                    .is_some_and(|host| !host.as_str().contains('@')),
            "enter only the Console HTTPS origin"
        );

        #[allow(deprecated, reason = "standalone CLI uses the ring provider")]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(std::sync::Arc::new(provider))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        let password = rpassword::prompt_password("VMOtter password: ").context("read password")?;
        let response = agent
            .post(format!("{console}/api/login"))
            .header("Origin", console)
            .send_json(json!({"username":self.username,"password":password}))
            .context("sign in to the Console")?;
        let cookie = response
            .headers()
            .get_all("Set-Cookie")
            .iter()
            .filter_map(|header| header.to_str().ok())
            .filter_map(|header| header.split(';').next()?.split_once('='))
            .find_map(|(name, value)| {
                (name == "__Host-vmotter_session")
                    .then(|| Uuid::parse_str(value).ok())
                    .flatten()
            })
            .context("Console did not return a VMOtter session")?;
        let cookie = format!("__Host-vmotter_session={cookie}");
        let session = Console {
            agent,
            origin: console,
            cookie: &cookie,
        };
        let result = self.command.execute(&session);
        let _ = session
            .agent
            .post(format!("{console}/api/logout"))
            .header("Origin", console)
            .header("Cookie", &cookie)
            .send_empty();
        result
    }
}

struct Console<'a> {
    agent: ureq::Agent,
    origin: &'a str,
    cookie: &'a str,
}

impl Console<'_> {
    fn get(&self, path: &str) -> Result<Value> {
        self.decode(
            self.agent
                .get(format!("{}{path}", self.origin))
                .header("Cookie", self.cookie)
                .call(),
        )
    }

    fn post(&self, path: &str, payload: Value) -> Result<Value> {
        self.decode(
            self.agent
                .post(format!("{}{path}", self.origin))
                .header("Origin", self.origin)
                .header("Cookie", self.cookie)
                .send_json(payload),
        )
    }

    fn delete(&self, path: &str) -> Result<()> {
        self.agent
            .delete(format!("{}{path}", self.origin))
            .header("Origin", self.origin)
            .header("Cookie", self.cookie)
            .call()
            .context("VMOtter Console request failed")?;
        Ok(())
    }

    fn decode(
        &self,
        response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Value> {
        let mut response = response.context("VMOtter Console request failed")?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()
            .context("read Console response")?;
        serde_json::from_slice(&bytes).context("decode Console response")
    }
}

impl Action {
    fn execute(self, console: &Console<'_>) -> Result<Value> {
        match self {
            Self::Options => console.get("/api/vks/options"),
            Self::List => console.get("/api/vks/clusters"),
            Self::Status { cluster } => {
                let base = format!("/api/vks/clusters/{cluster}");
                let listed = console.get("/api/vks/clusters")?;
                let id = cluster.to_string();
                let current = listed.as_array().context("invalid cluster list")?.iter()
                    .find(|entry| entry["id"].as_str() == Some(id.as_str()))
                    .context("cluster is unavailable to this account")?;
                let inventory = console.get(&format!("{base}/nodes"))?;
                Ok(json!({
                    "cluster":current,
                    "nodes":inventory["nodes"],
                    "updates":inventory["updates"],
                    "observed_at":inventory["observed_at"],
                    "operations":console.get(&format!("{base}/operations"))?,
                    "control_plane_patches":console.get(&format!("{base}/control-plane-patches"))?,
                }))
            }
            Self::Create { name,region,vpc,zone,version,request_id } => {
                console.decode(console.agent.post(format!("{}/api/vks/clusters",console.origin))
                    .header("Origin",console.origin)
                    .header("Cookie",console.cookie)
                    .header("Idempotency-Key",request_id.to_string())
                    .send_json(json!({"name":name,"region_id":region,"vpc_id":vpc,"zone_id":zone,"version":version})))
            }
            Self::Retry { cluster, operation, generation, failed_attempt } => console.post(
                &format!("/api/vks/clusters/{cluster}/operations/{operation}/retry"),
                json!({"generation":generation,"failed_attempt":failed_attempt}),
            ),
            Self::Patch { cluster,version,run_at,request_id } => console.post(
                &format!("/api/vks/clusters/{cluster}/control-plane-patches"),
                json!({"version":version,"run_at":run_at,"request_id":request_id}),
            ),
            Self::Nodes { cluster } => console.get(&format!("/api/vks/clusters/{cluster}/nodes")),
            Self::NodeOptions { cluster } => console.get(&format!("/api/vks/clusters/{cluster}/node-options")),
            Self::AddNodes { cluster,subnet,count,profile } => console.post(
                &format!("/api/vks/clusters/{cluster}/nodes"),
                json!({"request_id":profile.request_id,"count":count,"subnet_id":subnet,"release_id":profile.release,
                    "template_id":profile.template,"template_revision":profile.template_revision}),
            ),
            Self::RemoveNode { cluster,node } => {
                console.delete(&format!("/api/vks/clusters/{cluster}/nodes/{node}"))?;
                Ok(json!({"node_id":node,"state":"accepted"}))
            }
            Self::UpdateNodes { cluster,nodes,revision,profile } => console.post(
                &format!("/api/vks/clusters/{cluster}/node-updates"),
                json!({"request_id":profile.request_id,"node_ids":nodes,"revision":revision,"release_id":profile.release,
                    "template_id":profile.template,"template_revision":profile.template_revision}),
            ),
            Self::CancelNodeUpdate { cluster,operation } => {
                console.delete(&format!("/api/vks/clusters/{cluster}/node-updates/{operation}"))?;
                Ok(json!({"operation_id":operation,"state":"cancelled"}))
            }
            Self::Rollout { cluster,group,group_id,revision,profile } => {
                ensure!(!group.is_empty() && group.len()<=63 && group.as_bytes()[0].is_ascii_alphanumeric()
                    && group.as_bytes()[group.len()-1].is_ascii_alphanumeric()
                    && group.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c==b'-'),
                    "invalid VKS worker group name");
                console.post(&format!("/api/vks/clusters/{cluster}/worker-groups/{group}/rollouts"),
                    json!({"request_id":profile.request_id,"group_id":group_id,"revision":revision,"release_id":profile.release,
                        "template_id":profile.template,"template_revision":profile.template_revision}))
            }
            Self::Credentials { cluster } => console.get(&format!("/api/vks/clusters/{cluster}/credentials")),
            Self::Revoke { cluster, credential } => {
                console.delete(&format!("/api/vks/clusters/{cluster}/credentials/{credential}"))?;
                Ok(json!({"credential_id":credential,"state":"revoked"}))
            }
            Self::Kubeconfig { cluster, output } => {
                ensure!(!output.exists(), "kubeconfig output already exists");
                let directory = output.parent().filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let mut file = tempfile::NamedTempFile::new_in(directory).context("open kubeconfig output")?;
                let issued = console.decode(console.agent
                    .post(format!("{}/api/vks/clusters/{cluster}/kubeconfig",console.origin))
                    .header("Origin",console.origin)
                    .header("Cookie",console.cookie)
                    .send_empty())?;
                let config = issued.get("kubeconfig").filter(|value| value.is_object())
                    .context("Console did not return a kubeconfig")?;
                serde_json::to_writer_pretty(file.as_file_mut(), config).context("encode kubeconfig")?;
                writeln!(file).context("finish kubeconfig")?;
                file.persist_noclobber(&output).map_err(|error| error.error)
                    .context("save kubeconfig without overwriting an existing file")?;
                Ok(json!({"output":output,"expires_at":issued["expires_at"],"credential_id":issued["credential_id"]}))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn vks_commands_use_cluster_and_node_identifiers() {
        let id = "11111111-1111-4111-8111-111111111111";
        let parse = |args: &[&str]| {
            crate::Cli::try_parse_from(
                [
                    "vmotter",
                    "vks",
                    "--console",
                    "https://example.org",
                    "--username",
                    "alice",
                ]
                .into_iter()
                .chain(args.iter().copied()),
            )
        };
        let help = parse(&["--help"]).err().unwrap().to_string();
        assert!(
            help.contains("add-nodes")
                && help.contains("node-options")
                && !help.contains("worker group")
        );
        for action in ["nodes", "node-options", "status"] {
            assert!(parse(&[action, id]).is_ok());
        }
        assert!(parse(&["remove-node", id, id]).is_ok());
        assert!(parse(&["remove-node", id]).is_err());
        assert!(parse(&["cancel-node-update", id, id]).is_ok());
        let flags = [
            "--release",
            "stable",
            "--template",
            id,
            "--template-revision",
            "1",
            "--request-id",
            id,
        ];
        assert!(parse(&[&["add-nodes", id, "--subnet", id][..], &flags].concat()).is_ok());
        assert!(
            parse(
                &[
                    &["add-nodes", id, "--subnet", id, "--count", "0"][..],
                    &flags
                ]
                .concat()
            )
            .is_err()
        );
        assert!(
            parse(
                &[
                    &["update-nodes", id, "--nodes", id, "--revision", "1"][..],
                    &flags
                ]
                .concat()
            )
            .is_ok()
        );
        assert!(
            parse(
                &[
                    &["rollout", id, "legacy", "--group-id", id, "--revision", "1"][..],
                    &flags
                ]
                .concat()
            )
            .is_ok()
        );
    }
}
