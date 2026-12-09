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
    pub hostname: String,
    pub targets: Vec<SocketAddrV4>,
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
    guest_subnet: Ipv4Addr,
    guest_prefix: u8,
    public_interface: String,
    guest_interface: String,
    public_addresses: BTreeSet<Ipv4Addr>,
    hostname_suffix: String,
    nginx_config: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub generation: i64,
    pub policy: Policy,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub generation: i64,
    pub applied: bool,
    pub http_routes: usize,
    pub tcp_routes: usize,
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
                    && hostnames.insert(&pool.hostname)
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
            "user www-data;\npid /run/vmotter-edge-nginx.pid;\nevents {{ worker_connections 256; }}\nhttp {{\n  server {{ listen {} default_server; return 404; }}\n",
            config.listen
        );
        for route in &self.http {
            result.push_str(&format!(
                "  server {{ listen {}; server_name {}; location / {{ proxy_set_header Host $host; proxy_pass http://{}; }} }}\n",
                config.listen, route.hostname, route.target
            ));
        }
        for (index, pool) in self.load_balancers.iter().enumerate() {
            if pool.targets.is_empty() {
                result.push_str(&format!(
                    "  server {{ listen {}; server_name {}; return 503; }}\n",
                    config.listen, pool.hostname
                ));
                continue;
            }
            let upstream = format!("vmotter_pool_{index}");
            result.push_str(&format!(
                "  upstream {upstream} {{\n    zone {upstream} 64k;\n"
            ));
            for target in &pool.targets {
                result.push_str(&format!(
                    "    server {target} max_fails=1 fail_timeout=10s;\n"
                ));
            }
            result.push_str(&format!(
                "  }}\n  server {{ listen {}; server_name {}; location / {{ proxy_set_header Host $host; proxy_connect_timeout 2s; proxy_next_upstream error timeout http_502 http_503 http_504; proxy_pass http://{upstream}; }} }}\n",
                config.listen, pool.hostname
            ));
        }
        result.push_str("}\n");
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
        generation: snapshot.generation,
        applied: outcome.is_ok(),
        http_routes: policy.http.len() + policy.load_balancers.len(),
        tcp_routes: policy.tcp.len(),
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
                    hostname: "lb-web.example.net".into(),
                    targets: vec![
                        "10.72.0.14:8080".parse().unwrap(),
                        "10.72.0.15:8081".parse().unwrap(),
                    ],
                },
                HttpLoadBalancer {
                    hostname: "lb-empty.example.net".into(),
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
        assert!(nginx.contains("server_name lb-empty.example.net; return 503;"));
        policy.load_balancers[0].targets[1] = "10.73.0.15:8081".parse().unwrap();
        assert!(policy.validate(&config).is_err());
    }
}
