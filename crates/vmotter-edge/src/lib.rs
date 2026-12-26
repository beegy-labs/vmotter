mod gateway;
mod https;
mod kubernetes_drain;
mod policy;
mod traffic;
mod ssh_version;
mod web_alias;
pub use web_alias::serve_web_alias;
pub use ssh_version::serve_ssh;

pub use gateway::{
    DhcpLease, DhcpReservation, DhcpSubnet, GatewayDrain, MAX_WITHDRAWALS, Withdrawal, valid_ipv4_prefix,
};
pub use traffic::{EdgeBytes, Traffic, TrafficWindow};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

pub const MAX_ROUTES: usize = 256;
pub const KUBERNETES_API_PORT: u16 = 6443;
pub const MAX_BALANCER_TARGETS: usize = 16;
pub const MAX_EGRESS_EXCLUSIONS: usize = 128;
pub const NON_INTERNET_IPV4: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/3",
];

#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub http: Vec<HttpRoute>,
    pub tcp: Vec<TcpRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_balancers: Vec<HttpLoadBalancer>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub target_subnets: BTreeMap<SocketAddrV4, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub managed_dhcp: BTreeMap<Uuid, DhcpSubnet>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub egress_exclusions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawals: Vec<Withdrawal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gateway_drains: Vec<GatewayDrain>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_tls: Vec<SshTlsRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kubernetes_tls: Vec<KubernetesTlsRoute>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kubernetes_drains: BTreeMap<Uuid, SocketAddrV4>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub web_aliases: Vec<WebAliasRoute>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebAliasRoute {
    pub hostname: String,
    pub target: SocketAddrV4,
    pub route_uid: Uuid,
    pub cluster_generation: i64,
    pub route_generation: i64,
    pub port_id: Uuid,
    pub vm_id: Uuid,
    pub node_uid: Uuid,
    pub validity: RouteValidity,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KubernetesTlsRoute {
    pub hostname: String,
    pub target: SocketAddrV4,
    pub validity: RouteValidity,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SshTlsRoute {
    pub hostname: String,
    pub target: SocketAddrV4,
    pub validity: RouteValidity,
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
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
    #[serde(default)]
    https: Option<TlsListener>,
    #[serde(default)]
    web_aliases: bool,
    external_https_fallback: Option<SocketAddrV4>,
    #[serde(default)]
    web_alias_public_addresses: BTreeSet<Ipv4Addr>,
    guest_subnet: Ipv4Addr,
    guest_prefix: u8,
    #[serde(default)]
    managed_subnets: BTreeMap<Uuid, ManagedSubnet>,
    #[serde(default)]
    managed_dnsmasq: bool,
    public_interface: String,
    guest_interface: String,
    public_addresses: BTreeSet<Ipv4Addr>,
    kubernetes: Option<KubernetesProxy>,
    kubernetes_tls: Option<KubernetesTls>,
    ssh_ports: Option<[u16; 2]>,
    ssh_tls: Option<TlsListener>,
    ssh_version_listen: Option<SocketAddrV4>,
    hostname_suffix: String,
    nginx_config: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedSubnet {
    /// A co-located worker uses vmo_<zone>, separate from Edge conntrack.
    worker_bridge_zone: Option<u16>,
    vpc: Uuid,
    network: Ipv4Addr,
    prefix: u8,
    interface: String,
    dhcp_server: Option<Ipv4Addr>,
    #[serde(default)]
    internet: bool,
    #[serde(default)]
    resolvers: Vec<Ipv4Addr>,
}

impl ManagedSubnet {
    fn mask(&self) -> u32 {
        u32::MAX << (32 - self.prefix)
    }

    fn contains_host(&self, address: Ipv4Addr) -> bool {
        let address = u32::from(address);
        let mask = self.mask();
        address & mask == u32::from(self.network) && ![0, 1, !mask].contains(&(address & !mask))
    }

    fn gateway(&self) -> Ipv4Addr {
        (u32::from(self.network) + 1).into()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KubernetesProxy {
    listen: SocketAddrV4,
    upstream: String,
    server_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KubernetesTls {
    suffix: String,
    #[serde(rename = "web_backend_port")]
    _legacy_web_backend_port: Option<u16>,
    upstreams: BTreeSet<Ipv4Addr>,
}

impl KubernetesTls {
    fn reserves(&self, hostname: &str) -> bool {
        let hostname = hostname.to_ascii_lowercase();
        hostname == self.suffix || hostname.ends_with(&format!(".{}",self.suffix))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TlsListener {
    listen: SocketAddrV4,
    certificate: PathBuf,
    key: PathBuf,
}

impl TlsListener {
    fn valid_files(&self) -> bool {
        [&self.certificate, &self.key].into_iter().all(|path| {
            path.is_absolute() && path.to_str().is_some_and(|value| {
                value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-/.".contains(&byte))
            })
        })
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_offer: Option<Uuid>,
    pub generation: i64,
    pub policy: Policy,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_offer: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_offer: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_leases: Option<Vec<DhcpLease>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawn: Vec<Withdrawal>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub drained_gateway_ports: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drained_kubernetes: BTreeMap<Uuid, SocketAddrV4>,
    pub generation: i64,
    pub applied: bool,
    pub http_routes: usize,
    pub tcp_routes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_bytes: Option<EdgeBytes>,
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
        self.validate_managed_subnets()?;
        if let Some(proxy) = &self.kubernetes {
            ensure!(
                proxy.listen.port() > 1023 && valid_hostname(&proxy.upstream),
                "invalid Kubernetes proxy"
            );
        }
        if self.web_aliases {
            ensure!(self.has_public_https()
                && [web_alias::PROXY_PORT,web_alias::LEGACY_PORT].iter().all(|port| {
                    self.listen.port() != *port
                        && self.private_listener.as_ref().is_none_or(|listener| listener.listen.port() != *port)
                        && self.kubernetes.as_ref().is_none_or(|listener| listener.listen.port() != *port)
                        && self.ssh_tls.as_ref().is_none_or(|listener| listener.listen.port() != *port)
                        && self.ssh_version_listen.is_none_or(|listener| listener.port() != *port)
                        && self.ssh_ports.is_none_or(|[start,end]| !(*port>=start && *port<=end))
                }), "web aliases require a dedicated HTTPS listener and free loopback ports");
        }
        if let Some(fallback) = self.external_https_fallback {
            ensure!(self.web_aliases && self.https.is_none()
                && (fallback.ip().is_private() || fallback.ip().is_loopback())
                && ![0, 443, web_alias::PROXY_PORT].contains(&fallback.port()),
                "external HTTPS aliases require a separate private fallback listener");
        }
        ensure!(self.web_alias_public_addresses.is_empty()
            || (self.web_aliases && self.web_alias_public_addresses.iter().all(|ip| {
                !ip.is_private() && !ip.is_loopback() && !ip.is_link_local()
                    && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_documentation()
                    && !ip.is_broadcast()
            })), "use public IPv4 addresses for alias DNS verification");
        if let Some(https) = &self.https {
            let port = https.listen.port();
            ensure!(
                (port == 443 || port > 1023)
                    && self.listen.port() != port
                    && self.private_listener.as_ref().is_none_or(|listener| listener.listen.port() != port)
                    && self.kubernetes.as_ref().is_none_or(|proxy| proxy.listen.port() != port)
                    && self.ssh_tls.as_ref().is_none_or(|ssh| ssh.listen.port() != port)
                    && self.ssh_ports.is_none_or(|[start, end]| !(start..=end).contains(&port))
                    && https.valid_files(),
                "HTTPS requires a separate port and absolute certificate and key paths"
            );
        }
        if let Some(api) = &self.kubernetes_tls {
            let port = KUBERNETES_API_PORT;
            ensure!(
                self.has_public_https()
                    && valid_hostname(&api.suffix) && api.suffix==api.suffix.to_ascii_lowercase()
                    && api.suffix.ends_with(&format!(".{}",self.hostname_suffix))
                    && !api.upstreams.is_empty() && api.upstreams.len()<=MAX_ROUTES
                    && api.upstreams.iter().all(Ipv4Addr::is_private)
                    && self.listen.port()!=port
                    && self.private_listener.as_ref().is_none_or(|listener| listener.listen.port()!=port)
                    && self.kubernetes.as_ref().is_none_or(|legacy| legacy.listen.port()!=port
                        || legacy.server_name.as_ref().is_some_and(|host|
                            valid_hostname(host) && host == &host.to_ascii_lowercase() && !api.reserves(host)))
                    && self.ssh_tls.as_ref().is_none_or(|ssh| ssh.listen.port()!=port)
                    && self.ssh_ports.is_none_or(|[first,last]| !(first..=last).contains(&port)),
                "managed Kubernetes TLS requires an exclusive listener on 6443 and approved private upstreams"
            );
        }
        if let Some(addr) = self.ssh_version_listen {
            ensure!(
                addr.port() == 22 && !addr.ip().is_unspecified()
                    && self.ssh_tls.is_none()
                    && self.ssh_ports.is_none_or(|[start, end]| !(start..=end).contains(&22)),
                "VersionAddendum requires an exclusive SSH listener on a specific IPv4 address at port 22"
            );
        }
        if let Some(ssh) = &self.ssh_tls {
            ensure!(
                ssh.listen.port() > 1023
                    && ssh.listen.port() != self.listen.port()
                    && self
                        .kubernetes
                        .as_ref()
                        .is_none_or(|proxy| proxy.listen.port() != ssh.listen.port())
                    && self
                        .private_listener
                        .as_ref()
                        .is_none_or(|private| private.listen.port() != ssh.listen.port())
                    && self.ssh_ports.is_none_or(|[start, end]| !(start..=end).contains(&ssh.listen.port()))
                    && ssh.valid_files(),
                "SSH over TLS requires a dedicated port and trusted certificate files"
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

    fn has_public_https(&self) -> bool {
        self.external_https_fallback.is_some()
            || self.https.as_ref().is_some_and(|tls| tls.listen.port() == 443)
    }

    fn validate_managed_subnets(&self) -> Result<()> {
        ensure!(
            self.managed_subnets.len() <= 64,
            "too many managed Edge subnets"
        );
        let mut networks = Vec::new();
        let mut interfaces = BTreeSet::new();
        let legacy_mask = u32::MAX << (32 - self.guest_prefix);
        networks.push((u32::from(self.guest_subnet) & legacy_mask, legacy_mask));
        for (id, subnet) in &self.managed_subnets {
            ensure!(
                !id.is_nil()
                    && !subnet.vpc.is_nil()
                    && (16..=30).contains(&subnet.prefix)
                    && subnet.network.is_private()
                    && Self::valid_interface(&subnet.interface)
                    && subnet.interface != self.public_interface
                    && subnet.interface != self.guest_interface
                    && (!subnet.internet || self.managed_dnsmasq)
                    && subnet.resolvers.len() <= 3
                    && subnet.resolvers.iter().all(|ip| !ip.is_unspecified()
                        && !ip.is_loopback()
                        && !ip.is_multicast()
                        && *ip != subnet.gateway())
                    && interfaces.insert(&subnet.interface),
                "invalid managed Edge subnet"
            );
            if let Some(zone) = subnet.worker_bridge_zone {
                let bridge = format!("vmo_{zone}");
                ensure!(zone != 0 && self.managed_dnsmasq
                    && bridge != self.public_interface && bridge != self.guest_interface
                    && self.managed_subnets.values().all(|other| other.interface != bridge)
                    && self.managed_subnets.values().filter(|other| other.worker_bridge_zone == Some(zone)).count() == 1,
                    "a local worker requires its own dedicated bridge and conntrack zone");
            }
            let network = u32::from(subnet.network);
            let mask = subnet.mask();
            ensure!(
                network & mask == network
                    && Ipv4Addr::from(network | !mask).is_private()
                    && subnet.dhcp_server.is_none_or(|server| {
                        self.managed_dnsmasq && subnet.contains_host(server)
                    })
                    && networks.iter().all(|(other, other_mask)| {
                        let common = mask & other_mask;
                        network & common != other & common
                    }),
                "managed Edge subnets must be canonical, private and non-overlapping"
            );
            networks.push((network, mask));
        }
        Ok(())
    }

    fn allows_hostname(&self, hostname: &str) -> bool {
        valid_hostname(hostname) && hostname.ends_with(&format!(".{}", self.hostname_suffix))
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
    result.context("replace the managed service configuration")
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
            https::render(&config, &Policy::default())?.as_bytes(),
        )?;
    }
    nginx(&config, &["-t"])?;
    Ok(())
}

fn apply(config: &Config, policy: &Policy) -> Result<()> {
    policy.validate(config)?;
    let next = https::render(config, policy)?;
    let dhcp = gateway::changes(config, policy)?;
    let old_firewall = if dhcp.is_empty() {
        None
    } else {
        invoke(
            Command::new("/usr/sbin/nft").args(["add", "table", "ip", "vmotter_edge"]),
            None,
        )?;
        let firewall = invoke(
            Command::new("/usr/sbin/nft").args(["list", "table", "ip", "vmotter_edge"]),
            None,
        )?;
        Some(format!(
            "delete table ip vmotter_edge\n{}",
            String::from_utf8(firewall)?
        ))
    };
    let check = |rules: &str| {
        invoke(
            Command::new("/usr/sbin/nft").args(["--check", "--file", "-"]),
            Some(rules),
        )
    };
    let mut rules = policy.nftables(config, traffic::meter_start());
    if check(&rules).is_err() {
        rules = policy.nftables(config, None);
        check(&rules)?;
        eprintln!("Edge byte counters unavailable on this host");
    }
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
    for (index, service) in dhcp.iter().enumerate() {
        if let Err(error) = service.apply() {
            for previous in dhcp[..=index].iter().rev() {
                if let Err(error) = previous.restore() {
                    eprintln!("VMOtter Edge DHCP rollback: {error:#}");
                }
            }
            if let Some(rules) = &old_firewall {
                invoke(
                    Command::new("/usr/sbin/nft").args(["--file", "-"]),
                    Some(rules),
                )
                .context("restore the previous Edge firewall")?;
            }
            if changed {
                install_config(&config.nginx_config, &previous)?;
                nginx(config, &["-s", "reload"])?;
            }
            return Err(error.context("activate managed Edge DHCP"));
        }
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
    input.push_str("header = \"X-VMOtter-Gateway-Drain: 1\"\n");
    input.push_str("header = \"X-VMOtter-Route-Evidence: 1\"\n");
    if let Some(api) = &config.kubernetes_tls {
        input.push_str(&format!("header = \"X-VMOtter-Kubernetes-Port: {KUBERNETES_API_PORT}\"\n"));
        input.push_str("header = \"X-VMOtter-Kubernetes-Drain: 1\"\n");
        input.push_str(&format!("header = \"X-VMOtter-Kubernetes-TLS: {}\"\n",api.suffix));
        let upstreams = api.upstreams.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
        input.push_str(&format!("header = \"X-VMOtter-Kubernetes-Upstreams: {upstreams}\"\n"));
    }
    if config.web_aliases {
        input.push_str("header = \"X-VMOtter-Web-Aliases: 1\"\n");
        let addresses = if config.web_alias_public_addresses.is_empty() {
            &config.public_addresses
        } else {
            &config.web_alias_public_addresses
        };
        let addresses = addresses.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
        input.push_str(&format!("header = \"X-VMOtter-Web-Alias-Addresses: {addresses}\"\n"));
    }
    if config.https.is_some() || config.external_https_fallback.is_some() {
        input.push_str("header = \"X-VMOtter-Direct-HTTPS: 1\"\n");
    }
    if !config.managed_subnets.is_empty() {
        input.push_str("header = \"X-VMOtter-Managed-Subnets: 1\"\n");
    }
    if config.managed_dnsmasq {
        input.push_str("header = \"X-VMOtter-Managed-DHCP: 1\"\n");
        input.push_str("header = \"X-VMOtter-Managed-Egress: 1\"\n");
        input.push_str("header = \"X-VMOtter-Withdrawals: 1\"\n");
    }
    if config.ssh_version_listen.is_some() {
        input.push_str("header = \"X-VMOtter-SSH-VersionAddendum: 1\"\n");
    }
    if let Some(ssh) = &config.ssh_tls {
        input.push_str(&format!(
            "header = \"X-VMOtter-SSH-TLS-Port: {}\"\n",
            ssh.listen.port()
        ));
    }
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
    // Serialize fetch, activation and reporting so an older local poll cannot
    // restore a reservation after a newer poll has confirmed withdrawal.
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config.nginx_config.with_extension("edge.lock"))?;
    lock.lock()?;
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
    // Applying the next table resets its counters.
    let edge_bytes = traffic::read_meter();
    let outcome = apply(&config, &policy)
        .and_then(|()| web_alias::publish(&config, &policy).context("publish web alias policy"))
        .and_then(|()| ssh_version::publish(&config, &policy).context("publish SSH policy"));
    let status = Status {
        gateway_offer: snapshot.gateway_offer,
        drained_gateway_ports: if outcome.is_ok() {
            gateway::drained_gateway_ports(&policy)
        } else {
            BTreeSet::new()
        },
        route_offer: snapshot.route_offer,
        drained_kubernetes: if outcome.is_ok() {
            kubernetes_drain::confirmed(&policy)
        } else {
            BTreeMap::new()
        },
        managed_leases: if outcome.is_ok() && config.managed_dnsmasq && !policy.managed_dhcp.is_empty() {
            match gateway::leases(&policy) {
                Ok(leases) => Some(leases),
                Err(error) => {
                    eprintln!("VMOtter managed DHCP observation: {error:#}");
                    None
                }
            }
        } else {
            None
        },
        withdrawn: if outcome.is_ok() {
            gateway::withdrawn(&policy)
        } else {
            Vec::new()
        },
        generation: snapshot.generation,
        applied: outcome.is_ok(),
        http_routes: policy.http.len() + policy.load_balancers.len(),
        tcp_routes: policy.tcp.len() + policy.ssh_tls.len(),
        edge_bytes,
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

    pub(super) fn config() -> Config {
        Config {
            controller: "https://console.example.net".into(),
            listen: "127.0.0.1:8087".parse().unwrap(),
            private_listener: None,
            https: None,
            web_aliases: false,
            external_https_fallback: None,
            web_alias_public_addresses: BTreeSet::new(),
            kubernetes: None,
            kubernetes_tls: None,
            ssh_ports: None,
            ssh_tls: None,
            ssh_version_listen: None,
            guest_subnet: "10.72.0.0".parse().unwrap(),
            guest_prefix: 24,
            managed_subnets: BTreeMap::new(),
            managed_dnsmasq: false,
            public_interface: "eth0".into(),
            guest_interface: "br-guests".into(),
            public_addresses: ["192.0.2.21".parse().unwrap()].into(),
            hostname_suffix: "example.net".into(),
            nginx_config: "/etc/vmotter/nginx.conf".into(),
        }
    }

    #[test]
    fn managed_kubernetes_uses_6443_without_changing_web_https() {
        let mut config = config();
        config.https = Some(TlsListener {
            listen: "0.0.0.0:443".parse().unwrap(),
            certificate: "/etc/vmotter/fullchain.pem".into(),
            key: "/etc/vmotter/privkey.pem".into(),
        });
        config.kubernetes_tls = Some(KubernetesTls {
            suffix: "api.example.net".into(), _legacy_web_backend_port: None,
            upstreams: ["10.33.4.5".parse().unwrap()].into(),
        });
        config.validate().unwrap();
        let mut policy = Policy {
            http: vec![HttpRoute { hostname: "web.example.net".into(), target: "10.72.0.4:80".parse().unwrap() }],
            kubernetes_tls: vec![KubernetesTlsRoute {
                hostname: "vks-00000000000000000000000000000001.api.example.net".into(),
                target: "10.33.4.5:6443".parse().unwrap(),
                validity: RouteValidity { from: 2010, until: 2013 },
            }],
            ..Default::default()
        };
        policy.validate(&config).unwrap();
        let rendered = policy.nginx(&config);
        assert!(rendered.contains("listen 0.0.0.0:6443; ssl_preread on;"));
        assert!(rendered.contains("listen 0.0.0.0:443 ssl; server_name web.example.net"));
        assert!(!rendered.contains("listen 127.0.0.1:9443"));
        assert!(rendered.contains("$vmotter_tls_target { default \"\";"));
        assert!(rendered.contains("api[.]example[.]net:(2010|2011|2012)[.][0-9][0-9][0-9]$ 10.33.4.5:6443"));
        config.kubernetes = Some(KubernetesProxy {
            listen: "192.0.2.21:6443".parse().unwrap(),
            upstream: "legacy.internal.example.net".into(),
            server_name: None,
        });
        assert!(config.validate().is_err());
        config.kubernetes.as_mut().unwrap().server_name = Some("legacy.api-other.example.net".into());
        config.validate().unwrap();
        let shared = policy.nginx(&config);
        assert_eq!(shared.matches("listen 192.0.2.21:6443").count(),1);
        assert!(shared.contains("~*^legacy[.]api-other[.]example[.]net: vmotter_legacy_kube;"));
        assert!(shared.contains("server legacy.internal.example.net:6443;"));
        config.https = None;
        config.web_aliases = true;
        config.external_https_fallback = Some("10.33.4.9:444".parse().unwrap());
        config.web_alias_public_addresses.insert("1.1.1.1".parse().unwrap());
        config.validate().unwrap();
        let external = policy.nginx(&config);
        assert!(!external.contains("listen 0.0.0.0:443"));
        assert!(external.contains("$vmotter_tls_target { default vmotter_legacy_kube;"));
        assert!(external.contains("~*^(?:[^:]+[.])?api[.]example[.]net: \"\";"));
        config.kubernetes = None;
        let operation = Uuid::new_v4();
        policy.kubernetes_drains.insert(operation, policy.kubernetes_tls[0].target);
        assert!(policy.validate(&config).is_err());
        policy.kubernetes_drains.clear();
        policy.kubernetes_tls[0].target = "10.33.4.6:6443".parse().unwrap();
        assert!(policy.validate(&config).is_err());
        policy.kubernetes_tls[0].target = "10.33.4.5:22".parse().unwrap();
        assert!(policy.validate(&config).is_err());
        policy.kubernetes_tls[0].target = "10.33.4.5:6443".parse().unwrap();
        policy.kubernetes_tls[0].hostname = "external.example.net".into();
        assert!(policy.validate(&config).is_err());
        policy.kubernetes_tls.clear();
        assert!(policy.nginx(&config).contains("$vmotter_tls_target { default \"\";"));
        policy.kubernetes_drains.insert(operation, "10.33.4.5:6443".parse().unwrap());
        policy.validate(&config).unwrap();
        assert!(policy.nftables(&config, None).contains(
            "ip daddr 10.33.4.5 tcp dport 6443 tcp flags & (fin | syn | rst | ack) == syn reject with tcp reset"
        ));
        policy.kubernetes_drains.insert(operation, "10.33.4.6:6443".parse().unwrap());
        assert!(policy.validate(&config).is_err());
        policy.kubernetes_drains.clear();
        policy.http[0].hostname = "web.api.example.net".into();
        assert!(policy.validate(&config).is_err());
    }

    #[test]
    fn alias_https_preserves_the_legacy_listener_and_requires_a_managed_target() {
        let mut config = config();
        config.web_aliases = true;
        config.https = Some(TlsListener {
            listen: "0.0.0.0:443".parse().unwrap(),
            certificate: "/etc/vmotter/https/fullchain.pem".into(),
            key: "/etc/vmotter/https/privkey.pem".into(),
        });
        let subnet = Uuid::new_v4();
        config.managed_subnets.insert(subnet,ManagedSubnet {
            worker_bridge_zone: None,
            vpc: Uuid::new_v4(),network:"172.29.54.0".parse().unwrap(),prefix:24,interface:"vks0".into(),dhcp_server: None,internet:false,resolvers:Vec::new(),
        });
        config.validate().unwrap();
        let target = "172.29.54.12:31000".parse().unwrap();
        let mut policy = Policy {
            web_aliases: vec![WebAliasRoute {
                hostname: "customer.example.org".into(),target,route_uid:Uuid::new_v4(),port_id:Uuid::new_v4(),
                vm_id:Uuid::new_v4(),node_uid:Uuid::new_v4(),cluster_generation:1,route_generation:1,
                validity:RouteValidity { from:100,until:130 },
            }],
            ..Default::default()
        };
        assert!(policy.validate(&config).is_err());
        policy.target_subnets.insert(target,subnet);
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        assert!(nginx.contains("listen 0.0.0.0:443; ssl_preread on;"));
        assert!(nginx.contains("customer.example.org 127.0.0.1:18443;"));
        assert!(nginx.contains("listen 127.0.0.1:18444 ssl proxy_protocol"));
        assert!(nginx.contains("real_ip_header proxy_protocol"));
        assert!(!policy.public_http_hosts().any(|name| name=="customer.example.org"));
        let long_host = format!("vks-{}.web.seoul.public.example.net", Uuid::new_v4().simple());
        assert!(long_host.len() > 63 && valid_hostname(&long_host));
        policy.http.push(HttpRoute {
            hostname: long_host.clone(),
            target: "10.72.0.4:80".parse().unwrap(),
        });
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        assert!(nginx.contains(&format!("server_name {long_host};")));
        assert!(nginx.contains("server_names_hash_bucket_size 512;"));
        assert_eq!(nginx.matches("map_hash_bucket_size 512;").count(), 2);

        // A newly approved control plane must not invalidate an existing alias
        // when the web listener was started before the API upstream changed.
        policy.kubernetes_tls.push(KubernetesTlsRoute {
            hostname: "vks-00000000000000000000000000000002.api.example.net".into(),
            target: "10.33.4.6:6443".parse().unwrap(),
            validity: RouteValidity { from: 100, until: 130 },
        });
        assert!(policy.validate(&config).is_err());
        let mut aliases = web_alias::listener_policy(&policy);
        assert_eq!(aliases.web_aliases, policy.web_aliases);
        assert!(aliases.kubernetes_tls.is_empty());
        aliases.validate(&config).unwrap();
        aliases.target_subnets.clear();
        assert!(aliases.validate(&config).is_err());
        config.kubernetes_tls = Some(KubernetesTls {
            suffix: "api.example.net".into(),
            _legacy_web_backend_port: None,
            upstreams: ["10.33.4.6".parse().unwrap()].into(),
        });
        config.validate().unwrap();
        policy.validate(&config).unwrap();
    }

    #[test]
    fn edge_https_is_public_only_and_cannot_share_ssh_or_forwarded_tcp_ports() {
        let mut config = config();
        config.https = Some(TlsListener {
            listen: "0.0.0.0:443".parse().unwrap(),
            certificate: "/etc/vmotter/https/fullchain.pem".into(),
            key: "/etc/vmotter/https/privkey.pem".into(),
        });
        config.private_listener = Some(PrivateListener {
            listen: "127.0.0.1:9086".parse().unwrap(),
            suffix: "private.example.net".to_owned(),
        });
        config.validate().unwrap();

        let mut policy = Policy {
            load_balancers: vec![
                HttpLoadBalancer {
                    hostname: "web.seoul.public.example.net".into(),
                    targets: vec!["10.72.0.14:8080".parse().unwrap()],
                    validity: None,
                    resource_id: None,
                    public: true,
                    private_hostname: None,
                },
                HttpLoadBalancer {
                    hostname: "private.example.net".into(),
                    targets: vec!["10.72.0.15:8080".parse().unwrap()],
                    validity: None,
                    resource_id: None,
                    public: false,
                    private_hostname: Some("db.private.example.net".into()),
                },
            ],
            ..Policy::default()
        };
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        assert!(nginx.contains("listen 0.0.0.0:443 ssl; server_name web.seoul.public.example.net;"));
        assert!(nginx.contains("listen 127.0.0.1:9086; server_name db.private.example.net;"));
        assert!(nginx.contains("if ($host != $vmotter_tls_host) { return 421; }"));
        assert_eq!(nginx.matches("listen 0.0.0.0:443 ssl").count(), 2);

        policy.tcp.push(TcpRoute {
            public: "192.0.2.21:443".parse().unwrap(),
            target: "10.72.0.14:22".parse().unwrap(),
        });
        assert!(policy.validate(&config).is_err());
        config.https.as_mut().unwrap().listen = "192.0.2.21:2443".parse().unwrap();
        config.ssh_tls = config.https.as_ref().map(|tls| TlsListener {
            listen: tls.listen,
            certificate: tls.certificate.clone(),
            key: tls.key.clone(),
        });
        assert!(config.validate().is_err());
    }

    #[test]
    fn ssh_tls_requires_an_exact_live_sni_route_and_keeps_kubernetes_listener() {
        let mut config = config();
        config.kubernetes = Some(KubernetesProxy {
            listen: "127.0.0.1:6443".parse().unwrap(),
            upstream: "api.cluster.example.net".into(),
            server_name: None,
        });
        let mut policy = Policy {
            ssh_tls: vec![SshTlsRoute {
                hostname: "a.seoul.public.example.net".into(),
                target: "10.72.0.14:22".parse().unwrap(),
                validity: RouteValidity {
                    from: 100,
                    until: 103,
                },
            }],
            ..Policy::default()
        };
        assert!(policy.validate(&config).is_err());
        config.ssh_tls = Some(TlsListener {
            listen: "192.0.2.21:2443".parse().unwrap(),
            certificate: "/etc/vmotter/ssh/fullchain.pem".into(),
            key: "/etc/vmotter/ssh/privkey.pem".into(),
        });
        config.validate().unwrap();
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        assert!(nginx.contains("default \"\";"));
        assert!(nginx.contains(
            "~^a[.]seoul[.]public[.]example[.]net:(100|101|102)[.][0-9][0-9][0-9]$ 10.72.0.14:22;"
        ));
        assert!(nginx.contains("proxy_pass api.cluster.example.net:6443;"));
        assert_eq!(nginx.matches("stream {").count(), 1);
        policy.ssh_tls[0].target = "10.72.0.14:2222".parse().unwrap();
        assert!(policy.validate(&config).is_err());
    }

    #[test]
    fn managed_targets_require_exact_non_overlapping_subnet_approval() {
        let mut config = config();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let vpc = Uuid::new_v4();
        config.managed_subnets.insert(
            a,
            ManagedSubnet {
                worker_bridge_zone: None,
                vpc,
                network: "172.30.1.0".parse().unwrap(),
                prefix: 24,
                interface: "vmo_a".into(),
                dhcp_server: None,
                internet: false,
                resolvers: Vec::new(),
            },
        );
        config.managed_subnets.insert(
            b,
            ManagedSubnet {
                worker_bridge_zone: None,
                vpc: Uuid::new_v4(),
                network: "172.30.2.0".parse().unwrap(),
                prefix: 24,
                interface: "vmo_b".into(),
                dhcp_server: None,
                internet: false,
                resolvers: Vec::new(),
            },
        );
        config.validate().unwrap();
        let target = "172.30.1.10:22".parse().unwrap();
        let mut policy = Policy {
            tcp: vec![TcpRoute {
                public: "192.0.2.21:2022".parse().unwrap(),
                target,
            }],
            ..Policy::default()
        };
        assert!(policy.validate(&config).is_err());
        policy.target_subnets.insert(target, b);
        assert!(policy.validate(&config).is_err());
        policy.target_subnets.insert(target, a);
        assert!(policy.validate(&config).is_ok());
        let rules = policy.nftables(&config, None);
        assert!(rules.contains("oifname \"vmo_a\" ct status dnat"));
        assert!(rules.contains("oifname != \"vmo_a\" ip daddr 172.30.1.10 tcp dport 22 drop"));
        assert!(!rules.contains("ct zone 14096"));
        config.managed_dnsmasq = true;
        config.managed_subnets.get_mut(&a).unwrap().worker_bridge_zone = Some(14096);
        let patched = policy.nftables(&config, None);
        let (output, forward) = patched.split_once("chain managed_forward").unwrap();
        assert!(!output.contains("ct zone 14096"));
        assert!(forward.contains("ct zone 14096 ct direction original ip saddr 172.30.1.1 ip daddr 172.30.1.10 tcp dport 22 accept"));
        assert!(forward.contains("oifname != \"vmo_a\" ip daddr 172.30.1.10 tcp dport 22 drop"));
        config.managed_subnets.get_mut(&a).unwrap().worker_bridge_zone = None;
        config.managed_subnets.get_mut(&b).unwrap().network = "172.30.1.0".parse().unwrap();
        assert!(config.validate().is_err());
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
            ..Policy::default()
        };
        policy.validate(&config).unwrap();
        assert!(
            policy
                .nginx(&config)
                .contains("proxy_pass http://10.72.0.14:8080")
        );
        assert!(
            policy
                .nftables(&config, Some(30.5))
                .contains("ip daddr 192.0.2.21 tcp dport 22 dnat to 10.72.0.14:22")
        );
        let rules = policy.nftables(&config, Some(30.5));
        assert!(rules.contains("ct direction reply"));
        assert!(rules.contains("tcp dport 8087 counter name edge_rx"));
        assert!(!policy.nftables(&config, None).contains("edge_rx"));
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

        let backend = "172.30.1.2:8080".parse().unwrap();
        let vpc = Uuid::new_v4();
        for (index, owner) in [(1, vpc), (2, vpc), (3, Uuid::new_v4())] {
            let subnet = Uuid::new_v4();
            config.managed_subnets.insert(subnet, ManagedSubnet {
                worker_bridge_zone: None,
                vpc: owner,
                network: format!("172.30.{index}.0").parse().unwrap(),
                prefix: 24,
                interface: format!("vxlan{index}"),
                dhcp_server: None,
                internet: false,
                resolvers: Vec::new(),
            });
            if index == 1 {
                policy.target_subnets.insert(backend, subnet);
            }
        }
        policy.load_balancers[0].targets = vec![backend];
        policy.validate(&config).unwrap();
        let nginx = policy.nginx(&config);
        let private = nginx.lines().find(|line| line.contains("server_name lb-web.private")).unwrap();
        assert!(private.contains("allow 172.30.1.0/24;"));
        assert!(private.contains("allow 172.30.2.0/24;"));
        assert!(private.contains("deny all;"));
        assert!(!private.contains("172.30.3.0/24"));
        let public = nginx.lines().find(|line| line.contains("server_name lb-web.example")).unwrap();
        assert!(!public.contains("deny all;"));
    }
}
