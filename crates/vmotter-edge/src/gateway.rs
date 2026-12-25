use super::{Config, Policy, invoke, valid_hostname};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Command;
use uuid::Uuid;

const DNSMASQ_DIR: &str = "/etc/vmotter/edge-dhcp";

pub const MAX_WITHDRAWALS: usize = 32;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Withdrawal {
    pub port: Uuid,
    pub offer: Uuid,
    pub subnet: Uuid,
    pub address: Ipv4Addr,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayDrain {
    pub port: Uuid,
    pub subnet: Uuid,
    pub address: Ipv4Addr,
}

fn tcp_sockets(address: Ipv4Addr) -> Result<Vec<u8>> {
    invoke(
        Command::new("/usr/bin/timeout")
            .args(["2s", "/usr/bin/ss", "-4", "-Htan", "dst", &address.to_string()]),
        None,
    )
}

pub(super) fn drained_gateway_ports(policy: &Policy) -> BTreeSet<Uuid> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    policy
        .gateway_drains
        .iter()
        .take_while(|_| std::time::Instant::now() < deadline)
        .filter(|drain| match tcp_sockets(drain.address) {
            Ok(sockets) => std::str::from_utf8(&sockets).is_ok_and(|output| {
                output.lines().all(|line| line.starts_with("TIME-WAIT "))
            }),
            Err(error) => {
                eprintln!("VMOtter Edge Gateway drain for {}: {error:#}", drain.port);
                false
            }
        })
        .map(|drain| drain.port)
        .collect()
}

fn lease_file(subnet: Uuid) -> Result<String> {
    let path = format!("/var/lib/vmotter/edge-dhcp/{subnet}.leases");
    match fs::read_to_string(path) {
        Ok(data) => Ok(data),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

fn live_lease(data: &str, address: Ipv4Addr, now: u64) -> Result<bool> {
    for line in data.lines() {
        let mut fields = line.split_whitespace();
        let expiry: u64 = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("invalid DHCP lease"))?
            .parse()?;
        let _mac = fields.next();
        let ip: Ipv4Addr = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("invalid DHCP lease"))?
            .parse()?;
        if ip == address && (expiry == 0 || expiry > now) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn drained(subnet: Uuid, address: Ipv4Addr) -> Result<bool> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    if live_lease(&lease_file(subnet)?, address, now)? {
        return Ok(false);
    }
    if !tcp_sockets(address)?.is_empty() {
        return Ok(false);
    }
    let address = address.to_string();

    // IPv4 NAT can place the guest address in either direction of the tuple.
    // No unqualified conntrack command may modify the Edge's shared table.
    for field in ["--orig-src", "--orig-dst", "--reply-src", "--reply-dst"] {
        let run = |operation| {
            invoke(
                Command::new("/usr/bin/timeout").args([
                    "2s",
                    "/usr/sbin/conntrack",
                    "-f",
                    "ipv4",
                    operation,
                    field,
                    &address,
                ]),
                None,
            )
        };
        if !run("-L")?.is_empty() {
            run("-D")?;
            if !run("-L")?.is_empty() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn withdrawn(policy: &Policy) -> Vec<Withdrawal> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    policy
        .withdrawals
        .iter()
        .copied()
        .take_while(|_| std::time::Instant::now() < deadline)
        .filter(|target| match drained(target.subnet, target.address) {
            Ok(done) => done,
            Err(error) => {
                eprintln!("VMOtter Edge withdrawal for {}: {error:#}", target.port);
                false
            }
        })
        .collect()
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpReservation {
    pub address: Ipv4Addr,
    pub mac: String,
    pub label: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpSubnet {
    pub vpc: Uuid,
    pub network: Ipv4Addr,
    pub prefix: u8,
    pub reservations: Vec<DhcpReservation>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpLease {
    pub subnet: Uuid,
    pub address: Ipv4Addr,
    pub mac: String,
    pub expires_at: u64,
}

pub(super) fn leases(policy: &Policy) -> Result<Vec<DhcpLease>> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let mut leases = Vec::new();
    for (subnet, plan) in &policy.managed_dhcp {
        let data = lease_file(*subnet)?;
        for line in data.lines() {
            let mut fields = line.split_whitespace();
            if let (Some(expires_at), Some(mac), Some(address)) = (
                fields.next().and_then(|raw| raw.parse::<u64>().ok()),
                fields.next(),
                fields.next().and_then(|raw| raw.parse::<Ipv4Addr>().ok()),
            ) && expires_at > now
                && plan.reservations.iter().any(|entry| entry.address == address && entry.mac.eq_ignore_ascii_case(mac))
            {
                leases.push(DhcpLease { subnet: *subnet, address, mac: mac.to_ascii_lowercase(), expires_at });
            }
        }
    }
    Ok(leases)
}

pub fn valid_ipv4_prefix(prefix: &str) -> bool {
    let Some((address, bits)) = prefix.split_once('/') else { return false; };
    let (Ok(address), Ok(bits)) = (address.parse::<Ipv4Addr>(), bits.parse::<u8>()) else {
        return false;
    };
    bits <= 32
        && u32::from(address).trailing_zeros() >= u32::from(32 - bits)
        && format!("{address}/{bits}") == prefix
}

pub(super) fn validate(config: &Config, policy: &Policy) -> Result<()> {
    ensure!(
        policy.egress_exclusions.len() <= super::MAX_EGRESS_EXCLUSIONS
            && policy.egress_exclusions.iter().all(|prefix| valid_ipv4_prefix(prefix)),
        "invalid managed Edge egress exclusions"
    );
    ensure!(
        policy.managed_dhcp.is_empty() || config.managed_dnsmasq,
        "managed DHCP is not enabled on this Edge"
    );
    ensure!(policy.withdrawals.len() <= MAX_WITHDRAWALS, "too many Edge withdrawals");
    let mut ports = BTreeSet::new();
    let mut addresses = BTreeSet::new();
    for entry in &policy.withdrawals {
        ensure!(
            !entry.port.is_nil() && !entry.offer.is_nil() && ports.insert(entry.port) && addresses.insert(entry.address)
                && config.managed_subnets.get(&entry.subnet).is_some_and(|subnet| subnet.contains_host(entry.address))
                && policy.managed_dhcp.get(&entry.subnet).is_some_and(|plan| {
                    plan.reservations.iter().all(|reservation| reservation.address != entry.address)
                }),
            "an Edge withdrawal must retire an unreserved address in its managed subnet"
        );
    }
    ensure!(
        policy.gateway_drains.len() <= MAX_WITHDRAWALS
            && policy.gateway_drains.iter().all(|entry| {
                !entry.port.is_nil() && ports.insert(entry.port) && addresses.insert(entry.address)
                    && policy.managed_dhcp.get(&entry.subnet).is_some_and(|plan| {
                        plan.reservations.iter().any(|reservation| reservation.address == entry.address)
                    })
            }),
        "a Gateway drain requires a reserved address in its managed subnet"
    );
    let mut macs = BTreeSet::new();
    let mut labels = BTreeSet::new();
    for (id, lease_plan) in &policy.managed_dhcp {
        let Some(subnet) = config.managed_subnets.get(id) else {
            anyhow::bail!("the DHCP subnet is not installed on this Edge");
        };
        let mut ips = BTreeSet::new();
        ensure!(
            subnet.vpc == lease_plan.vpc
                && subnet.network == lease_plan.network
                && subnet.prefix == lease_plan.prefix,
            "Edge DHCP subnet differs from the Controller registry"
        );
        ensure!(
            lease_plan.reservations.len() <= 256,
            "too many DHCP reservations"
        );
        for reservation in &lease_plan.reservations {
            ensure!(
                subnet.contains_host(reservation.address)
                    && ips.insert(reservation.address)
                    && reservation.mac.len() == 17
                    && reservation.mac.split(':').count() == 6
                    && reservation
                        .mac
                        .split(':')
                        .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit()))
                    && u8::from_str_radix(&reservation.mac[..2], 16)
                        .is_ok_and(|byte| byte & 1 == 0)
                    && macs.insert(reservation.mac.to_ascii_lowercase())
                    && !reservation.label.contains('.')
                    && valid_hostname(&reservation.label)
                    && labels.insert(&reservation.label),
                "invalid or duplicated managed DHCP reservation"
            );
        }
    }
    Ok(())
}

fn dnsmasq(config: &Config, policy: &Policy) -> BTreeMap<Uuid, String> {
    let mut files = BTreeMap::new();
    for (id, lease_plan) in &policy.managed_dhcp {
        let subnet = &config.managed_subnets[id];
        let gateway = subnet.gateway();
        let mask = Ipv4Addr::from(subnet.mask());
        let mut output = format!(
            "bind-interfaces\ninterface={}\nlisten-address={gateway}\nexcept-interface=lo\nno-hosts\nno-resolv\nlocal=/home.arpa/\ndomain=home.arpa\n\
             dhcp-ignore=tag:!known\ndhcp-range={},static,{mask},1h\ndhcp-option=option:dns-server,{gateway}\n",
            subnet.interface, subnet.network,
        );
        if subnet.internet {
            output.push_str(&format!("dhcp-option=option:router,{gateway}\n"));
            for server in &subnet.resolvers {
                output.push_str(&format!("server={server}\n"));
            }
        } else {
            output.push_str("dhcp-option=option:router\n");
        }
        for entry in &lease_plan.reservations {
            output.push_str(&format!(
                "dhcp-host={},{},1h\nhost-record={}.home.arpa,{}\n",
                entry.mac, entry.address, entry.label, entry.address
            ));
        }
        files.insert(*id, output);
    }
    files
}

pub(super) struct Change {
    subnet: Uuid,
    next: Option<String>,
    previous: Option<Vec<u8>>,
    was_active: bool,
}

impl Change {
    fn write(&self, contents: Option<&[u8]>, active: bool) -> Result<()> {
        let path = Path::new(DNSMASQ_DIR).join(format!("{}.conf", self.subnet));
        if let Some(contents) = contents {
            super::install_config(&path, contents)?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }
        let operation = if active { "restart" } else { "stop" };
        service(self.subnet, &[operation])?;
        if active {
            service(self.subnet, &["is-active", "--quiet"])?;
        }
        Ok(())
    }

    pub(super) fn apply(&self) -> Result<()> {
        self.write(self.next.as_deref().map(str::as_bytes), self.next.is_some())
    }

    pub(super) fn restore(&self) -> Result<()> {
        self.write(self.previous.as_deref(), self.was_active)
    }
}

pub(super) fn changes(config: &Config, policy: &Policy) -> Result<Vec<Change>> {
    let root = Path::new(DNSMASQ_DIR);
    if !root.exists() && !config.managed_dnsmasq {
        return Ok(Vec::new());
    }
    ensure!(
        root.is_dir() && !root.is_symlink(),
        "install the managed Edge DHCP service first"
    );
    let next = dnsmasq(config, policy);
    let mut ids = BTreeSet::from_iter(next.keys().copied());
    for file in fs::read_dir(root)? {
        let path = file?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("conf")
            && let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse().ok())
        {
            ids.insert(id);
        }
    }
    let mut changes = Vec::new();
    for subnet in ids {
        let content = next.get(&subnet);
        let path = root.join(format!("{subnet}.conf"));
        ensure!(
            !path.is_symlink(),
            "DHCP configuration must be an Edge-owned regular file"
        );
        let previous = match fs::read(path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let was_active = service(subnet, &["is-active", "--quiet"]).is_ok();
        if previous.as_deref() == content.map(|s| s.as_bytes()) && content.is_some() == was_active {
            continue;
        }
        if let Some(content) = content {
            check_bridge(&config.managed_subnets[&subnet])?;
            check_dnsmasq(content)?;
        }
        changes.push(Change {
            subnet,
            next: content.cloned(),
            previous,
            was_active,
        });
    }
    Ok(changes)
}

fn check_bridge(subnet: &super::ManagedSubnet) -> Result<()> {
    let output = invoke(
        Command::new("/usr/sbin/ip").args([
            "-j",
            "-4",
            "address",
            "show",
            "dev",
            &subnet.interface,
        ]),
        None,
    )?;
    let links: serde_json::Value = serde_json::from_slice(&output)?;
    let gateway = subnet.gateway().to_string();
    ensure!(
        links[0]["addr_info"]
            .as_array()
            .is_some_and(|entries| entries
                .iter()
                .any(|entry| entry["local"] == gateway && entry["prefixlen"] == subnet.prefix)),
        "install the managed Edge gateway address on its dedicated interface"
    );
    if subnet.internet {
        ensure!(
            fs::read_to_string("/proc/sys/net/ipv4/ip_forward")?.trim() == "1",
            "enable IPv4 forwarding on the Edge"
        );
    }
    Ok(())
}

pub(super) fn nftables(config: &Config, policy: &Policy) -> String {
    if !config.managed_dnsmasq {
        return String::new();
    }
    let mut rules = String::from(
        "  chain subnet_input { type filter hook input priority filter; policy accept;\n",
    );
    for (id, subnet) in &config.managed_subnets {
        let iface = &subnet.interface;
        for (socket, network) in &policy.target_subnets {
            if network == id {
                rules.push_str(&format!("    iifname \"{iface}\" ip saddr {} tcp sport {} ct state established accept\n",
                    socket.ip(), socket.port()));
            }
        }
        for drain in policy.gateway_drains.iter().filter(|drain| &drain.subnet == id) {
            rules.push_str(&format!(
                "    iifname \"{iface}\" ip saddr {} ip daddr {} meta l4proto tcp ct direction reply ct state established accept\n",
                drain.address, subnet.gateway(),
            ));
        }
        if policy.managed_dhcp.contains_key(id) {
            let gateway = subnet.gateway();
            rules.push_str(&format!(
                "    iifname \"{iface}\" udp sport 68 udp dport 67 accept\n"
            ));
            for protocol in ["udp", "tcp"] {
                rules.push_str(&format!(
                    "    iifname \"{iface}\" ip daddr {gateway} {protocol} dport 53 accept\n"
                ));
            }
        }
        rules.push_str(&format!("    iifname \"{iface}\" drop\n"));
    }
    rules.push_str(
        "  }\n  chain subnet_forward { type filter hook forward priority filter; policy accept;\n",
    );
    let prohibited: BTreeSet<_> = super::NON_INTERNET_IPV4.iter().copied()
        .chain(policy.egress_exclusions.iter().map(String::as_str)).collect();
    let prohibited = prohibited.into_iter().collect::<Vec<_>>().join(", ");
    for (id, subnet) in &config.managed_subnets {
        let iface = &subnet.interface;
        if let Some(server) = subnet.dhcp_server
            && let Some(plan) = policy.managed_dhcp.get(id)
        {
            for client in plan.reservations.iter().filter(|entry| entry.address != server) {
                let address = client.address;
                let mac = &client.mac;
                rules.push_str(&format!(
                    "    iifname \"{iface}\" oifname \"{iface}\" ether saddr {mac} ip saddr {{ 0.0.0.0, {address} }} ip daddr {{ {server}, 255.255.255.255 }} udp sport 68 udp dport 67 accept\n"
                ));
                rules.push_str(&format!(
                    "    iifname \"{iface}\" oifname \"{iface}\" ip saddr {server} ip daddr {{ {address}, 255.255.255.255 }} udp sport 67 udp dport 68 accept\n"
                ));
            }
        }
        for route in &policy.tcp {
            if policy.target_subnets.get(&route.target) == Some(id) {
                rules.push_str(&format!(
                    "    iifname \"{}\" oifname \"{iface}\" ct status dnat ct original ip daddr {} ct original proto-dst {} ip daddr {} tcp dport {} accept\n",
                    config.public_interface, route.public.ip(), route.public.port(), route.target.ip(), route.target.port()
                ));
                rules.push_str(&format!(
                    "    iifname \"{iface}\" oifname \"{}\" ct status dnat ct direction reply ip saddr {} tcp sport {} ct state established accept\n",
                    config.public_interface, route.target.ip(), route.target.port()
                ));
            }
        }
        if subnet.internet
            && let Some(lease_plan) = policy.managed_dhcp.get(id)
        {
            rules.push_str(&format!(
                "    iifname \"{iface}\" ip daddr {{ {prohibited} }} ct direction original drop\n"
            ));
            for entry in &lease_plan.reservations {
                rules.push_str(&format!(
                    "    iifname \"{iface}\" oifname \"{}\" ip saddr {} ether saddr {} ct direction original ct state {{ new, established }} accept\n",
                    config.public_interface, entry.address, entry.mac
                ));
                rules.push_str(&format!(
                    "    iifname \"{}\" oifname \"{iface}\" ip daddr {} ct direction reply ct state {{ established, related }} accept\n",
                    config.public_interface, entry.address
                ));
            }
        }
        rules.push_str(&format!(
            "    iifname \"{iface}\" drop\n    oifname \"{iface}\" drop\n"
        ));
    }
    rules.push_str(
        "  }\n  chain subnet_nat { type nat hook postrouting priority srcnat; policy accept;\n",
    );
    for id in policy.managed_dhcp.keys() {
        let subnet = &config.managed_subnets[id];
        if subnet.internet {
            rules.push_str(&format!(
                "    iifname \"{}\" oifname \"{}\" ip saddr {}/{} masquerade\n",
                subnet.interface, config.public_interface, subnet.network, subnet.prefix
            ));
        }
    }
    rules.push_str("  }\n");
    rules
}

fn check_dnsmasq(content: &str) -> Result<()> {
    let directory = Path::new(DNSMASQ_DIR);
    let mut candidate = tempfile::NamedTempFile::new_in(directory)?;
    use std::io::Write as _;
    candidate.write_all(content.as_bytes())?;
    let flag = format!("--conf-file={}", candidate.path().display());
    invoke(
        Command::new("/usr/sbin/dnsmasq").args(["--test", &flag]),
        None,
    )?;
    Ok(())
}

fn service(id: Uuid, arguments: &[&str]) -> Result<Vec<u8>> {
    invoke(
        Command::new("/usr/bin/systemctl")
            .args(arguments)
            .arg(format!("vmotter-edge-dnsmasq@{id}.service")),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_subnet_gets_its_own_dns_and_only_opted_in_subnets_get_nat() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let vpc_a = Uuid::new_v4();
        let vpc_b = Uuid::new_v4();
        let mut config = super::super::tests::config();
        config.managed_dnsmasq = true;
        config.managed_subnets = serde_json::from_value(serde_json::json!({
            (a.to_string()): {"vpc":vpc_a,"network":"172.30.1.0","prefix":24,"interface":"vmo_a","internet":true,"dhcp_server":"172.30.1.2"},
            (b.to_string()): {"vpc":vpc_b,"network":"172.30.2.0","prefix":24,"interface":"vmo_b"}
        })).unwrap();
        let mut policy = Policy {
            managed_dhcp: BTreeMap::from([
                (
                    a,
                    DhcpSubnet {
                        vpc: vpc_a,
                        network: "172.30.1.0".parse().unwrap(),
                        prefix: 24,
                        reservations: vec![DhcpReservation {
                            address: "172.30.1.10".parse().unwrap(),
                            mac: "02:00:00:00:00:01".into(),
                            label: "project-a".into(),
                        }],
                    },
                ),
                (
                    b,
                    DhcpSubnet {
                        vpc: vpc_b,
                        network: "172.30.2.0".parse().unwrap(),
                        prefix: 24,
                        reservations: vec![DhcpReservation {
                            address: "172.30.2.10".parse().unwrap(),
                            mac: "02:00:00:00:00:02".into(),
                            label: "project-b".into(),
                        }],
                    },
                ),
            ]),
            ..Policy::default()
        };
        validate(&config, &policy).unwrap();
        let dns = dnsmasq(&config, &policy);
        assert!(dns[&a].contains("project-a.home.arpa"));
        assert!(!dns[&a].contains("project-b.home.arpa"));
        assert!(!dns[&b].contains("project-a.home.arpa"));
        assert!(dns[&b].contains("dhcp-option=option:router\n"));
        policy.egress_exclusions.insert("198.51.100.11/32".into());
        let nft = nftables(&config, &policy);
        assert!(nft.lines().any(|line| line.contains("198.51.100.11/32") && line.ends_with("drop")));
        assert!(nft.contains("172.30.1.0/24 masquerade"));
        assert!(!nft.contains("172.30.2.0/24 masquerade"));
        assert!(nft.contains(
            "iifname \"vmo_a\" oifname \"vmo_a\" ether saddr 02:00:00:00:00:01 ip saddr { 0.0.0.0, 172.30.1.10 } ip daddr { 172.30.1.2, 255.255.255.255 } udp sport 68 udp dport 67 accept"
        ));
        assert!(!nft.contains("iifname \"vmo_b\" oifname \"vmo_b\""));
        policy.gateway_drains.push(GatewayDrain {
            port: Uuid::new_v4(),
            subnet: a,
            address: "172.30.1.10".parse().unwrap(),
        });
        assert!(policy.validate(&config).is_ok());
        let nft = policy.nftables(&config, None);
        assert!(nft.contains(
            "ip daddr 172.30.1.10 tcp flags & (fin | syn | rst | ack) == syn reject with tcp reset"
        ));
        assert!(nft.contains(
            "iifname \"vmo_a\" ip saddr 172.30.1.10 ip daddr 172.30.1.1 meta l4proto tcp ct direction reply ct state established accept"
        ));
        policy.gateway_drains[0].subnet = b;
        assert!(validate(&config, &policy).is_err());
        policy.gateway_drains.clear();
        policy.managed_dhcp.get_mut(&a).unwrap().vpc = vpc_b;
        assert!(validate(&config, &policy).is_err());
    }
}
