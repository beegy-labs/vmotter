mod traffic;

pub use traffic::{Traffic, TrafficWindow};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

pub const MAX_ROUTES: usize = 256;
pub const MAX_BALANCER_TARGETS: usize = 16;

#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub http: Vec<HttpRoute>,
    pub tcp: Vec<TcpRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_balancers: Vec<HttpLoadBalancer>,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpLoadBalancer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validity: Option<RouteValidity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<uuid::Uuid>,
    pub hostname: String,
    pub targets: Vec<SocketAddrV4>,
    #[serde(default = "enabled")]
    pub public: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_hostname: Option<String>,
}

pub const GATEWAY_ROUTE_MAX_VALIDITY_SECONDS: u64 = 65;

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RouteValidity {
    pub from: u64,
    pub until: u64,
}

impl RouteValidity {
    fn valid(&self) -> bool {
        self.until
            .checked_sub(self.from)
            .is_some_and(|seconds| (1..=GATEWAY_ROUTE_MAX_VALIDITY_SECONDS).contains(&seconds))
    }

    fn nginx_guard(&self, index: usize, output: &mut String) -> String {
        // Nginx evaluates $msec on each request, so the check also works
        // when the agent has stopped. Only whole seconds in the authenticated
        // policy's interval are accepted. The upper boundary is exclusive.
        let seconds = (self.from..self.until)
            .map(|second| second.to_string())
            .collect::<Vec<_>>()
            .join("|");
        output.push_str(&format!(
            "  map $msec $vmotter_route_valid_{index} {{ default 0; ~^({seconds})[.][0-9][0-9][0-9]$ 1; }}\n"
        ));
        format!("if ($vmotter_route_valid_{index} = 0) {{ return 503; }} ")
    }
}

fn enabled() -> bool {
    true
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpRoute {
    pub hostname: String,
    pub target: SocketAddrV4,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TcpRoute {
    pub public: SocketAddrV4,
    pub target: SocketAddrV4,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    controller: String,
    listen: SocketAddrV4,
    #[serde(default)]
    private_listener: Option<PrivateListener>,
    guest_subnet: Ipv4Addr,
    guest_prefix: u8,
    public_interface: String,
    guest_interface: String,
    public_addresses: BTreeSet<Ipv4Addr>,
    kubernetes: Option<KubernetesProxy>,
    ssh_ports: Option<[u16; 2]>,
    hostname_suffix: String,
    nginx_config: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KubernetesProxy {
    listen: SocketAddrV4,
    upstream: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateListener {
    listen: SocketAddrV4,
    suffix: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_offer: Option<Uuid>,
    pub generation: i64,
    pub policy: Policy,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_offer: Option<Uuid>,
    pub generation: i64,
    pub applied: bool,
    pub http_routes: usize,
    pub tcp_routes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<Traffic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_window: Option<TrafficWindow>,
}

pub fn valid_hostname(hostname: &str) -> bool {
    !hostname.is_empty()
        && hostname.len() <= 253
        && hostname.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

impl Config {
    fn valid_interface(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 15
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.controller.starts_with("https://")
                && self.controller.contains(".")
                && !self
                    .controller
                    .contains(['\n', '\r', '"', '\\', '?', '#', '@'])
                && self.controller[8..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".:-".contains(c)),
            "use an HTTPS controller origin without a path"
        );
        ensure!(
            self.listen.port() > 1023,
            "use a dedicated listener port above 1023"
        );
        ensure!(
            self.guest_subnet.is_private() && (16..=30).contains(&self.guest_prefix),
            "use a private IPv4 guest subnet between /16 and /30"
        );
        if let Some(proxy) = &self.kubernetes {
            ensure!(
                proxy.listen.port() > 1023 && valid_hostname(&proxy.upstream),
                "invalid Kubernetes proxy"
            );
        }
        if let Some(listener) = &self.private_listener {
            ensure!(
                (listener.listen.ip().is_loopback() || self.allows_guest(listener.listen))
                    && listener.listen != self.listen
                    && listener.listen.port() > 1023
                    && valid_hostname(&listener.suffix)
                    && listener.suffix.contains('.'),
                "use a separate loopback or VXLAN listener and DNS suffix for private load balancers"
            );
        }
        ensure!(
            Self::valid_interface(&self.public_interface)
                && Self::valid_interface(&self.guest_interface)
                && self.public_interface != self.guest_interface,
            "use distinct, valid edge interfaces"
        );
        ensure!(
            valid_hostname(&self.hostname_suffix) && self.hostname_suffix.contains('.'),
            "use a valid DNS suffix for published HTTP routes"
        );
        ensure!(
            self.nginx_config.is_absolute()
                && self.nginx_config.to_str().is_some_and(|path| path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-/.".contains(&b))),
            "use an absolute Nginx configuration path"
        );
        Ok(())
    }

    fn allows_guest(&self, guest: SocketAddrV4) -> bool {
        let mask = u32::MAX << (32 - self.guest_prefix);
        let ip = u32::from(*guest.ip());
        guest.port() != 0
            && ip & mask == u32::from(self.guest_subnet) & mask
            && !matches!(ip & !mask, 0)
            && ip & !mask != !mask
    }

    fn allows_hostname(&self, hostname: &str) -> bool {
        valid_hostname(hostname) && hostname.ends_with(&format!(".{}", self.hostname_suffix))
    }
}

impl Policy {
    fn validate(&self, config: &Config) -> Result<()> {
        ensure!(
            self.http.len() + self.tcp.len() + self.load_balancers.len() <= MAX_ROUTES,
            "too many edge routes"
        );
        let mut hostnames = BTreeSet::new();
        let mut private_hostnames = BTreeSet::new();
        for http in &self.http {
            ensure!(
                config.allows_hostname(&http.hostname)
                    && hostnames.insert(&http.hostname)
                    && config.allows_guest(http.target),
                "invalid or duplicate HTTP route for {}",
                http.hostname
            );
        }
        for pool in &self.load_balancers {
            let mut sockets = BTreeSet::new();
            ensure!(
                config.allows_hostname(&pool.hostname)
                    && pool.validity.as_ref().is_none_or(RouteValidity::valid)
                    && hostnames.insert(&pool.hostname)
                    && (pool.public || pool.private_hostname.is_some())
                    && pool.private_hostname.as_ref().is_none_or(|hostname| {
                        config.private_listener.as_ref().is_some_and(|listener| {
                            valid_hostname(hostname)
                                && hostname.ends_with(&format!(".{}", listener.suffix))
                                && private_hostnames.insert(hostname)
                        })
                    })
                    && pool.targets.len() <= MAX_BALANCER_TARGETS
                    && pool
                        .targets
                        .iter()
                        .all(|target| config.allows_guest(*target) && sockets.insert(*target)),
                "invalid or duplicate HTTP load balancer for {}",
                pool.hostname
            );
        }
        let mut bindings = BTreeSet::new();
        for tcp in &self.tcp {
            ensure!(
                tcp.public.port() != 0
                    && config.public_addresses.contains(tcp.public.ip())
                    && config.ssh_ports.is_none_or(|[start, end]| {
                        tcp.target.port() == 22 && (start..=end).contains(&tcp.public.port())
                    })
                    && bindings.insert(tcp.public)
                    && config.allows_guest(tcp.target),
                "invalid or duplicate TCP route for {}",
                tcp.public
            );
        }
        Ok(())
    }

    fn nginx(&self, config: &Config) -> String {
        let mut result = format!(
            "user www-data;\npid /run/vmotter-edge-nginx.pid;\nevents {{ worker_connections 256; }}\nhttp {{\n  log_format vmotter_traffic '$server_name $request_length $bytes_sent $status';\n  server {{ listen {} default_server; return 404; }}\n",
            config.listen
        );
        if let Some(listener) = &config.private_listener {
            result.push_str(&format!(
                "  server {{ listen {} default_server; return 404; }}\n",
                listener.listen
            ));
        }
        for route in &self.http {
            result.push_str(&format!(
                "  server {{ listen {}; server_name {}; location / {{ proxy_set_header Host $host; proxy_pass http://{}; }} }}\n",
                config.listen, route.hostname, route.target
            ));
        }
        for (index, pool) in self.load_balancers.iter().enumerate() {
            let upstream_protocol = if pool.validity.is_some() {
                "proxy_http_version 1.1; "
            } else {
                ""
            };
            let guard = pool
                .validity
                .as_ref()
                .filter(|_| !pool.targets.is_empty())
                .map(|validity| validity.nginx_guard(index, &mut result))
                .unwrap_or_default();
            let upstream = format!("vmotter_pool_{index}");
            if !pool.targets.is_empty() {
                result.push_str(&format!(
                    "  upstream {upstream} {{\n    zone {upstream} 64k;\n"
                ));
                for target in &pool.targets {
                    result.push_str(&format!(
                        "    server {target} max_fails=1 fail_timeout=10s;\n"
                    ));
                }
                result.push_str("  }\n");
            }
            let log_format = if let Some(id) = pool.resource_id {
                let name = format!("vmotter_traffic_{index}");
                result.push_str(&format!(
                    "  log_format {name} '$server_name $request_length $bytes_sent $status {id}';\n"
                ));
                name
            } else {
                "vmotter_traffic".to_owned()
            };
            let private = config
                .private_listener
                .as_ref()
                .zip(pool.private_hostname.as_deref())
                .map(|(listener, hostname)| (listener.listen, hostname, true));
            let public = pool
                .public
                .then_some((config.listen, pool.hostname.as_str(), false));
            for (listen, hostname, private) in public.into_iter().chain(private) {
                let access = if private && !listen.ip().is_loopback() {
                    format!(
                        "allow {}/{}; deny all; ",
                        config.guest_subnet, config.guest_prefix
                    )
                } else {
                    String::new()
                };
                let log = format!(
                    "access_log syslog:server=unix:/dev/log,tag={},severity=info,nohostname {log_format};",
                    traffic::JOURNAL_TAG
                );
                if pool.targets.is_empty() {
                    result.push_str(&format!(
                        "  server {{ listen {listen}; server_name {hostname}; {log} return 503; }}\n"
                    ));
                } else {
                    result.push_str(&format!(
                        "  server {{ listen {listen}; server_name {hostname}; {log} {guard}location / {{ {access}{upstream_protocol}proxy_set_header Host $host; proxy_connect_timeout 2s; proxy_next_upstream error timeout http_502 http_503 http_504; proxy_pass http://{upstream}; }} }}\n"
                    ));
                }
            }
        }
        result.push_str("}\n");
        if let Some(proxy) = &config.kubernetes {
            result.insert_str(
                0,
                "load_module /usr/lib/nginx/modules/ngx_stream_module.so;\n",
            );
            result.push_str(&format!(
                "stream {{ server {{ listen {}; proxy_connect_timeout 6s; proxy_timeout 1h; proxy_pass {}:6443; }} }}\n",
                proxy.listen, proxy.upstream
            ));
        }
        result
    }

    fn nftables(&self, config: &Config) -> String {
        let mut result = String::from(
            "table ip vmotter_edge\ndelete table ip vmotter_edge\ntable ip vmotter_edge {\n  chain prerouting { type nat hook prerouting priority dstnat; policy accept;\n",
        );
        for route in &self.tcp {
            result.push_str(&format!(
                "    iifname \"{}\" ip daddr {} tcp dport {} dnat to {}\n",
                config.public_interface,
                route.public.ip(),
                route.public.port(),
                route.target
            ));
        }
        result.push_str("  }\n  chain postrouting { type nat hook postrouting priority srcnat; policy accept;\n");
        for route in &self.tcp {
            result.push_str(&format!(
                "    oifname \"{}\" ct status dnat ct original ip daddr {} ct original proto-dst {} ip daddr {} masquerade\n",
                config.guest_interface, route.public.ip(), route.public.port(), route.target.ip()
            ));
        }
        result.push_str("  }\n}\n");
        result
    }
}

fn invoke(command: &mut Command, input: Option<&str>) -> Result<Vec<u8>> {
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut process = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(input) = input {
        process
            .stdin
            .take()
            .context("open command input")?
            .write_all(input.as_bytes())?;
    }
    let output = process.wait_with_output()?;
    ensure!(
        output.status.success(),
        "{:?}: {}",
        command.get_program(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn read_config(path: &Path) -> Result<Config> {
    let config: Config = serde_json::from_slice(&fs::read(path)?)?;
    config.validate()?;
    Ok(config)
}

fn install_config(path: &Path, contents: &[u8]) -> Result<()> {
    let draft = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&draft)?;
    let result = file
        .write_all(contents)
        .and_then(|()| fs::rename(&draft, path));
    if result.is_err() {
        let _ = fs::remove_file(&draft);
    }
    result.context("replace the managed Nginx configuration")
}

fn nginx(config: &Config, arguments: &[&str]) -> Result<Vec<u8>> {
    invoke(
        Command::new("/usr/sbin/nginx")
            .args(["-c"])
            .arg(&config.nginx_config)
            .args(arguments),
        None,
    )
}

pub fn initialize(path: &Path) -> Result<()> {
    let config = read_config(path)?;
    if !config.nginx_config.try_exists()? {
        install_config(
            &config.nginx_config,
            Policy::default().nginx(&config).as_bytes(),
        )?;
    }
    nginx(&config, &["-t"])?;
    Ok(())
}

fn apply(config: &Config, policy: &Policy) -> Result<()> {
    policy.validate(config)?;
    let rules = policy.nftables(config);
    invoke(
        Command::new("/usr/sbin/nft").args(["--check", "--file", "-"]),
        Some(&rules),
    )?;
    let next = policy.nginx(config);
    let previous = fs::read(&config.nginx_config)?;
    let changed = previous != next.as_bytes();
    if changed {
        install_config(&config.nginx_config, next.as_bytes())?;
        if let Err(error) = nginx(config, &["-t"]).and_then(|_| nginx(config, &["-s", "reload"])) {
            install_config(&config.nginx_config, &previous)?;
            return Err(error.context("activate the edge Nginx configuration"));
        }
    }
    if let Err(error) = invoke(
        Command::new("/usr/sbin/nft").args(["--file", "-"]),
        Some(&rules),
    ) {
        if changed {
            install_config(&config.nginx_config, &previous)?;
            nginx(config, &["-s", "reload"])?;
        }
        return Err(error.context("activate edge forwarding rules"));
    }
    Ok(())
}

fn controller_request(
    config: &Config,
    token: &str,
    path: &str,
    status: Option<&Status>,
) -> Result<Vec<u8>> {
    // Send credentials through curl's stdin, keeping them out of the process arguments.
    let mut input = format!("header = \"Authorization: Bearer {token}\"\n");
    input.push_str("header = \"X-VMOtter-Traffic-Windows: 1\"\n");
    input.push_str("header = \"X-VMOtter-Gateway-Validity: 1\"\n");
    if let Some(status) = status {
        input.push_str("header = \"Content-Type: application/json\"\n");
        let json = serde_json::to_string(status)?;
        input.push_str(&format!("data = {}\n", serde_json::to_string(&json)?));
    }
    invoke(
        Command::new("/usr/bin/curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--max-time",
                "10",
                "--config",
                "-",
            ])
            .arg(format!("{}{path}", config.controller)),
        Some(&input),
    )
}

pub fn reconcile(path: &Path, token_file: &Path) -> Result<()> {
    let config = read_config(path)?;
    let token = fs::read_to_string(token_file)?;
    let token = token.trim();
    ensure!(
        token.len() >= 32
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid edge credential"
    );
    let body = controller_request(&config, token, "/edge/policy", None)?;
    let snapshot: Snapshot =
        serde_json::from_slice(&body).context("read the desired edge policy")?;
    let policy = snapshot.policy;
    let outcome = apply(&config, &policy);
    let status = Status {
        gateway_offer: snapshot.gateway_offer,
        generation: snapshot.generation,
        applied: outcome.is_ok(),
        http_routes: policy.http.len() + policy.load_balancers.len(),
        tcp_routes: policy.tcp.len(),
        traffic_window: if outcome.is_ok()
            && policy
                .load_balancers
                .iter()
                .any(|pool| pool.resource_id.is_some())
        {
            match traffic::collect_window(&config, &policy) {
                Ok(window) => Some(window),
                Err(error) => {
                    eprintln!("VMOtter edge metric window: {error:#}");
                    None
                }
            }
        } else {
            None
        },
        traffic: if outcome.is_ok() && !policy.load_balancers.is_empty() {
            match traffic::collect(&config, &policy) {
                Ok(traffic) => Some(traffic),
                Err(error) => {
                    eprintln!("VMOtter edge metrics: {error:#}");
                    None
                }
            }
        } else {
            None
        },
    };
    let reported = controller_request(&config, token, "/edge/status", Some(&status));
    outcome?;
    reported?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            controller: "https://console.example.net".into(),
            listen: "127.0.0.1:8087".parse().unwrap(),
            private_listener: None,
            kubernetes: None,
            ssh_ports: None,
            guest_subnet: "10.72.0.0".parse().unwrap(),
            guest_prefix: 24,
            public_interface: "eth0".into(),
            guest_interface: "br-guests".into(),
            public_addresses: ["192.0.2.21".parse().unwrap()].into(),
            hostname_suffix: "example.net".into(),
            nginx_config: "/etc/vmotter/nginx.conf".into(),
        }
    }

    #[test]
    fn gateway_validity_is_exclusive_and_leaves_manual_routes_unguarded() {
        let config = config();
        let policy = Policy {
            http: vec![HttpRoute {
                hostname: "manual.example.net".into(),
                target: "10.72.0.14:8080".parse().unwrap(),
            }],
            load_balancers: vec![HttpLoadBalancer {
                validity: Some(RouteValidity {
                    from: 100,
                    until: 103,
                }),
                resource_id: None,
                hostname: "gateway.example.net".into(),
                targets: vec!["10.72.0.15:8080".parse().unwrap()],
                public: true,
                private_hostname: None,
            }],
            ..Policy::default()
        };
        policy.validate(&config).unwrap();
        let rendered = policy.nginx(&config);
        assert!(rendered.contains("~^(100|101|102)[.][0-9][0-9][0-9]$ 1"));
        assert!(
            rendered
                .lines()
                .any(|line| line.contains("gateway.example.net")
                    && line.contains("proxy_http_version 1.1;")
                    && line.contains("if ($vmotter_route_valid_0 = 0) { return 503; }"))
        );
        assert!(
            rendered
                .lines()
                .any(|line| line.contains("manual.example.net")
                    && !line.contains("proxy_http_version")
                    && !line.contains("$vmotter_route_valid_0"))
        );
        assert!(
            !RouteValidity {
                from: 103,
                until: 100
            }
            .valid()
        );
        assert!(
            !RouteValidity {
                from: 100,
                until: 166
            }
            .valid()
        );
    }

    #[test]
    fn only_renders_managed_names_addresses_and_ports() {
        let config = config();
        let mut policy = Policy {
            http: vec![HttpRoute {
                hostname: "public.web.alice.example.net".into(),
                target: "10.72.0.14:8080".parse().unwrap(),
            }],
            tcp: vec![TcpRoute {
                public: "192.0.2.21:22".parse().unwrap(),
                target: "10.72.0.14:22".parse().unwrap(),
            }],
            load_balancers: Vec::new(),
        };
        policy.validate(&config).unwrap();
        assert!(
            policy
                .nginx(&config)
                .contains("proxy_pass http://10.72.0.14:8080")
        );
        assert!(
            policy
                .nftables(&config)
                .contains("ip daddr 192.0.2.21 tcp dport 22 dnat to 10.72.0.14:22")
        );
        policy.tcp[0].public = "192.0.2.20:22".parse().unwrap();
        assert!(policy.validate(&config).is_err());
        policy.tcp.clear();
        policy.http[0].hostname = "bad.example.net;".into();
        assert!(policy.validate(&config).is_err());
        policy.http[0].hostname = "public.web.alice.example.net".into();
        policy.http[0].target = "10.73.0.14:8080".parse().unwrap();
        assert!(policy.validate(&config).is_err());
    }

    #[test]
    fn renders_balanced_and_empty_hosts_and_rejects_targets_outside_the_guest_network() {
        let config = config();
        let mut policy = Policy {
            load_balancers: vec![
                HttpLoadBalancer {
                    validity: None,
                    resource_id: None,
                    hostname: "lb-web.example.net".into(),
                    public: true,
                    private_hostname: None,
                    targets: vec![
                        "10.72.0.14:8080".parse().unwrap(),
                        "10.72.0.15:8081".parse().unwrap(),
                    ],
                },
                HttpLoadBalancer {
                    validity: None,
                    resource_id: None,
                    hostname: "lb-empty.example.net".into(),
                    public: true,
                    private_hostname: None,
                    targets: Vec::new(),
                },
            ],
            ..Policy::default()
        };
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        assert!(nginx.contains("server 10.72.0.14:8080 max_fails=1"));
        assert!(nginx.contains("server 10.72.0.15:8081 max_fails=1"));
        assert!(nginx.contains("proxy_pass http://vmotter_pool_0;"));
        assert!(nginx.contains("server_name lb-empty.example.net; access_log syslog:"));
        policy.load_balancers[0].targets[1] = "10.73.0.15:8081".parse().unwrap();
        assert!(policy.validate(&config).is_err());
    }

    #[test]
    fn private_load_balancers_use_only_the_private_listener() {
        let mut config = config();
        config.private_listener = Some(PrivateListener {
            listen: "127.0.0.1:8086".parse().unwrap(),
            suffix: "private.example.net".into(),
        });
        let mut policy = Policy {
            load_balancers: vec![HttpLoadBalancer {
                validity: None,
                resource_id: None,
                hostname: "lb-web.example.net".into(),
                private_hostname: Some("lb-web.private.example.net".into()),
                public: false,
                targets: vec!["10.72.0.14:8080".parse().unwrap()],
            }],
            ..Policy::default()
        };
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        assert!(nginx.contains("listen 127.0.0.1:8086; server_name lb-web.private.example.net;"));
        assert!(!nginx.contains("server_name lb-web.example.net;"));
        policy.load_balancers[0].public = true;
        let nginx = policy.nginx(&config);
        assert!(nginx.contains("listen 127.0.0.1:8087; server_name lb-web.example.net;"));
        assert_eq!(
            nginx.matches("proxy_pass http://vmotter_pool_0;").count(),
            2
        );
    }
}
