//! First-host enforcement for an isolated bridge with preassigned addresses.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fmt::Write as _,
    io::{Read, Write as _},
    net::Ipv4Addr,
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BridgePolicy {
    bridge: String,
    ports: Vec<Port>,
    flows: Vec<Flow>,
    #[serde(default)]
    dhcp: Option<Dhcp>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Dhcp {
    gateway: Ipv4Addr,
    prefix: u8,
    mac: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Port {
    interface: String,
    address: Ipv4Addr,
    mac: String,
    #[serde(default)]
    dns_label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Flow {
    source: String,
    destination: String,
    protocol: Protocol,
    port: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Tcp,
    Udp,
}

fn safe_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn safe_mac(mac: &str) -> bool {
    let fields: Vec<_> = mac.split(':').collect();
    fields.len() == 6
        && fields
            .iter()
            .all(|field| field.len() == 2 && field.bytes().all(|c| c.is_ascii_hexdigit()))
        && u8::from_str_radix(fields[0], 16).is_ok_and(|first| first & 1 == 0)
}

impl BridgePolicy {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.bridge.starts_with("vmo_") && safe_interface(&self.bridge),
            "use a dedicated VMOtter bridge named vmo_*"
        );
        ensure!(
            self.ports.len() <= 256 && self.flows.len() <= 4096,
            "bridge policy exceeds limits"
        );
        let service_port = self.service_port();
        let mut interfaces = HashSet::new();
        let mut addresses = HashSet::new();
        let mut macs = HashSet::new();
        let mut names = HashSet::new();
        for port in &self.ports {
            ensure!(
                safe_interface(&port.interface)
                    && port.interface != self.bridge
                    && port.interface != service_port
                    && port.address.is_private()
                    && safe_mac(&port.mac)
                    && interfaces.insert(&port.interface)
                    && addresses.insert(port.address)
                    && macs.insert(port.mac.to_ascii_lowercase()),
                "invalid or duplicate bridge port"
            );
            if let Some(label) = &port.dns_label {
                ensure!(
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                        && names.insert(label),
                    "invalid or duplicate private DNS label"
                );
            }
        }
        if let Some(dhcp) = &self.dhcp {
            ensure!(
                safe_mac(&dhcp.mac) && macs.insert(dhcp.mac.to_ascii_lowercase()),
                "invalid or duplicate DHCP gateway MAC"
            );
            ensure!(
                (8..=30).contains(&dhcp.prefix) && dhcp.gateway.is_private(),
                "invalid DHCP gateway or prefix"
            );
            let mask = u32::MAX << (32 - dhcp.prefix);
            let gateway = u32::from(dhcp.gateway);
            let network = gateway & mask;
            let broadcast = network | !mask;
            ensure!(
                gateway == network + 1,
                "DHCP gateway must be the first usable address"
            );
            for port in &self.ports {
                let address = u32::from(port.address);
                ensure!(
                    (gateway + 1..broadcast).contains(&address),
                    "reserved address outside the DHCP subnet or unavailable"
                );
            }
        }
        Ok(())
    }

    fn render(&self) -> Result<String> {
        self.validate()?;
        let table = format!("vmotter_{}", self.bridge);
        let mut rules = format!(
            "add table bridge {table}\ndelete table bridge {table}\ntable bridge {table} {{\n"
        );
        writeln!(
            rules,
            "chain input {{ type filter hook input priority filter; policy accept; meta ibrname \"{}\" drop; }}",
            self.bridge
        )?;
        writeln!(
            rules,
            "chain output {{ type filter hook output priority filter; policy accept; meta obrname \"{}\" drop; }}",
            self.bridge
        )?;
        writeln!(
            rules,
            "chain forward {{ type filter hook forward priority filter; policy accept;"
        )?;
        self.service_rules(&mut rules)?;
        for flow in &self.flows {
            ensure!(
                flow.source != flow.destination && flow.port != 0,
                "invalid bridge flow"
            );
            let src = self
                .ports
                .iter()
                .find(|port| port.interface == flow.source)
                .context("unknown source port")?;
            let dst = self
                .ports
                .iter()
                .find(|port| port.interface == flow.destination)
                .context("unknown destination port")?;
            let proto = match flow.protocol {
                Protocol::Tcp => "tcp",
                Protocol::Udp => "udp",
            };
            // ARP is permitted only between the two ports in an approved flow.
            for (sender, receiver) in [(src, dst), (dst, src)] {
                writeln!(
                    rules,
                    "meta ibrname \"{}\" meta obrname \"{}\" iifname \"{}\" oifname \"{}\" ether saddr {} ether daddr {{ {}, ff:ff:ff:ff:ff:ff }} arp saddr ether {} arp saddr ip {} arp daddr ip {} accept",
                    self.bridge,
                    self.bridge,
                    sender.interface,
                    receiver.interface,
                    sender.mac,
                    receiver.mac,
                    sender.mac,
                    sender.address,
                    receiver.address
                )?;
            }
            writeln!(
                rules,
                "meta ibrname \"{}\" meta obrname \"{}\" iifname \"{}\" oifname \"{}\" ether saddr {} ether daddr {} ip saddr {} ip daddr {} {proto} dport {} ct direction original ct state {{ new, established }} accept",
                self.bridge,
                self.bridge,
                src.interface,
                dst.interface,
                src.mac,
                dst.mac,
                src.address,
                dst.address,
                flow.port
            )?;
            writeln!(
                rules,
                "meta ibrname \"{}\" meta obrname \"{}\" iifname \"{}\" oifname \"{}\" ether saddr {} ether daddr {} ip saddr {} ip daddr {} {proto} sport {} ct direction reply ct state established accept",
                self.bridge,
                self.bridge,
                dst.interface,
                src.interface,
                dst.mac,
                src.mac,
                dst.address,
                src.address,
                flow.port
            )?;
        }
        writeln!(rules, "meta ibrname \"{}\" drop", self.bridge)?;
        writeln!(rules, "meta obrname \"{}\" drop\n}}\n}}", self.bridge)?;
        Ok(rules)
    }
    fn service_port(&self) -> String {
        format!("vms_{}", self.bridge.strip_prefix("vmo_").unwrap_or(""))
    }

    fn service_rules(&self, rules: &mut String) -> Result<()> {
        let Some(dhcp) = &self.dhcp else {
            return Ok(());
        };
        let bridge = &self.bridge;
        let service = self.service_port();
        for Port {
            interface,
            address,
            mac,
            ..
        } in &self.ports
        {
            let request = format!(
                "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" iifname \"{interface}\" oifname \"{service}\" ether saddr {mac}"
            );
            let response = format!(
                "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" iifname \"{service}\" oifname \"{interface}\" ether saddr {}",
                dhcp.mac
            );
            let gateway = dhcp.gateway;
            let gateway_mac = &dhcp.mac;
            writeln!(
                rules,
                "{request} ether daddr {{ {gateway_mac}, ff:ff:ff:ff:ff:ff }} ip saddr {{ 0.0.0.0, {address} }} ip daddr {{ {gateway}, 255.255.255.255 }} udp sport 68 udp dport 67 accept"
            )?;
            writeln!(
                rules,
                "{response} ether daddr {{ {mac}, ff:ff:ff:ff:ff:ff }} ip saddr {gateway} ip daddr {{ {address}, 255.255.255.255 }} udp sport 67 udp dport 68 accept"
            )?;
            writeln!(
                rules,
                "{request} ether daddr {{ {gateway_mac}, ff:ff:ff:ff:ff:ff }} arp saddr ether {mac} arp saddr ip {address} arp daddr ip {gateway} accept"
            )?;
            writeln!(
                rules,
                "{response} ether daddr {{ {mac}, ff:ff:ff:ff:ff:ff }} arp saddr ether {gateway_mac} arp saddr ip {gateway} arp daddr ip {address} accept"
            )?;
            for protocol in ["udp", "tcp"] {
                writeln!(
                    rules,
                    "{request} ether daddr {gateway_mac} ip saddr {address} ip daddr {gateway} {protocol} dport 53 ct state {{ new, established }} accept"
                )?;
                writeln!(
                    rules,
                    "{response} ether daddr {mac} ip saddr {gateway} ip daddr {address} {protocol} sport 53 ct state established accept"
                )?;
            }
        }
        Ok(())
    }

    fn dnsmasq(&self) -> Result<String> {
        self.validate()?;
        let dhcp = self
            .dhcp
            .as_ref()
            .context("DHCP is disabled for this bridge policy")?;
        let mask = Ipv4Addr::from(u32::MAX << (32 - dhcp.prefix));
        let network = Ipv4Addr::from(u32::from(dhcp.gateway) & u32::from(mask));
        let mut config = format!(
            "interface=svc0\nexcept-interface=lo\nbind-interfaces\nno-hosts\nno-resolv\nlocal=/home.arpa/\ndomain=home.arpa\n             dhcp-range={network},static,{mask},1h\ndhcp-ignore=tag:!known\n             dhcp-option=option:router\ndhcp-option=option:dns-server,{}\n",
            dhcp.gateway
        );
        for port in &self.ports {
            writeln!(config, "dhcp-host={},{},1h", port.mac, port.address)?;
            if let Some(label) = &port.dns_label {
                writeln!(config, "host-record={label}.home.arpa,{}", port.address)?;
            }
        }
        Ok(config)
    }
}

pub fn render_bridge_policy(path: &Path) -> Result<String> {
    let policy: BridgePolicy = serde_json::from_reader(std::fs::File::open(path)?)?;
    policy.render()
}

pub fn render_bridge_dhcp(path: &Path) -> Result<String> {
    let policy: BridgePolicy = serde_json::from_reader(std::fs::File::open(path)?)?;
    policy.dnsmasq()
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq, Eq)]
pub(crate) struct Attachment {
    pub bridge: String,
    pub interface: String,
    pub mac: String,
}

pub(crate) fn prepare_attachment(path: &Path, interface: &str) -> Result<(Attachment, String)> {
    let policy: BridgePolicy = serde_json::from_reader(std::fs::File::open(path)?)?;
    let rules = policy.render()?;
    ensure!(
        interface.starts_with("vmp_"),
        "use a reserved VMOtter tap name starting with vmp_"
    );
    let port = policy
        .ports
        .iter()
        .find(|port| port.interface == interface)
        .context("tap has no active reservation in this policy")?;
    ensure!(
        policy.dhcp.is_some(),
        "configure reserved DHCP before attaching a VM"
    );
    let link = crate::inventory::run(
        "10s",
        "ip",
        &["-json", "-details", "link", "show", "dev", &policy.bridge],
    )?;
    let link: serde_json::Value = serde_json::from_str(&link)?;
    ensure!(
        link[0]["linkinfo"]["info_kind"] == "bridge",
        "the managed bridge is unavailable"
    );
    let dhcp = policy.dhcp.as_ref().context("missing DHCP configuration")?;
    let service = policy.service_port();
    let host_veth = crate::inventory::run(
        "10s",
        "ip",
        &["-json", "-details", "link", "show", "dev", &service],
    )?;
    let host_veth: serde_json::Value = serde_json::from_str(&host_veth)?;
    ensure!(
        host_veth[0]["linkinfo"]["info_kind"] == "veth" && host_veth[0]["master"] == policy.bridge,
        "the DHCP namespace port is not attached to the managed bridge"
    );
    let peer = crate::inventory::run(
        "10s",
        "ip",
        &[
            "-netns",
            &policy.bridge,
            "-json",
            "-details",
            "-4",
            "address",
            "show",
            "dev",
            "svc0",
        ],
    )?;
    let addresses: serde_json::Value = serde_json::from_str(&peer)?;
    ensure!(
        host_veth[0]["ifindex"]
            .as_u64()
            .is_some_and(|index| addresses[0]["link_index"] == index)
            && addresses[0]["ifindex"]
                .as_u64()
                .is_some_and(|index| host_veth[0]["link_index"] == index)
            && addresses[0]["address"]
                .as_str()
                .is_some_and(|mac| mac.eq_ignore_ascii_case(&dhcp.mac)),
        "the DHCP namespace interface does not match the managed veth and gateway MAC"
    );
    let namespace_links = crate::inventory::run(
        "10s",
        "ip",
        &["-netns", &policy.bridge, "-json", "link", "show"],
    )?;
    let namespace_links: Vec<serde_json::Value> = serde_json::from_str(&namespace_links)?;
    ensure!(
        namespace_links.len() == 2
            && namespace_links
                .iter()
                .all(|link| matches!(link["ifname"].as_str(), Some("svc0" | "lo"))),
        "the DHCP namespace must contain only its service veth and loopback"
    );
    let host_addresses = crate::inventory::run(
        "10s",
        "ip",
        &["-4", "-o", "address", "show", "dev", &policy.bridge],
    )?;
    ensure!(
        host_addresses.trim().is_empty(),
        "the managed bridge cannot have an IPv4 address in the host namespace"
    );
    let gateway = dhcp.gateway.to_string();
    ensure!(
        addresses[0]["addr_info"]
            .as_array()
            .is_some_and(|items| items.len() == 1
                && items[0]["local"].as_str() == Some(gateway.as_str())
                && items[0]["prefixlen"].as_u64() == Some(u64::from(dhcp.prefix))),
        "the namespace interface must have only the configured DHCP gateway address"
    );
    Ok((
        Attachment {
            bridge: policy.bridge,
            interface: port.interface.clone(),
            mac: port.mac.to_ascii_lowercase(),
        },
        rules,
    ))
}

pub fn apply_bridge_policy(path: &Path, check: bool) -> Result<()> {
    apply_rules(&render_bridge_policy(path)?, check)
}

pub fn sync_isolated_bridge(bridge: &str, input: impl Read) -> Result<()> {
    use crate::inventory::run;

    ensure!(
        bridge.starts_with("vmo_") && safe_interface(bridge),
        "invalid managed bridge"
    );
    let root = Path::new("/var/lib/vmotter/isolated-network").join(bridge);
    ensure!(
        root.is_dir() && !root.is_symlink(),
        "install this isolated bridge first"
    );
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("sync.lock"))?;
    lock.lock()?;
    let path = root.join("policy.json");
    let dns_path = root.join("dnsmasq.conf");
    ensure!(
        !path.is_symlink() && !dns_path.is_symlink(),
        "invalid managed bridge state files"
    );
    let saved_policy = std::fs::read(&path)?;
    let saved_dns = std::fs::read(&dns_path)?;
    let previous: BridgePolicy = serde_json::from_slice(&saved_policy)?;
    let mut bytes = Vec::new();
    input.take(524_289).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 524_288,
        "managed bridge policy exceeds the input limit"
    );
    let next: BridgePolicy = serde_json::from_slice(&bytes)?;
    ensure!(
        next.bridge == bridge && previous.bridge == bridge && next.dhcp == previous.dhcp,
        "the installed bridge and DHCP gateway must match the managed subnet"
    );
    let rules = next.render()?;
    let dns = next.dnsmasq()?;
    let unit = format!("vmotter-isolated-{bridge}.service");
    if bytes == saved_policy && dns.as_bytes() == saved_dns {
        run("10s", "systemctl", &["is-active", "--quiet", &unit])?;
        return Ok(());
    }
    apply_rules(&rules, true)?;
    let mut candidate = tempfile::NamedTempFile::new_in(&root)?;
    candidate.write_all(dns.as_bytes())?;
    let flag = format!("--conf-file={}", candidate.path().display());
    run("10s", "dnsmasq", &["--test", &flag])?;
    let write = |destination: &Path, contents: &[u8]| -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&root)?;
        file.write_all(contents)?;
        file.as_file().sync_all()?;
        file.persist(destination)?;
        Ok(())
    };
    let update = (|| -> Result<()> {
        write(&path, &bytes)?;
        write(&dns_path, dns.as_bytes())?;
        run("25s", "systemctl", &["restart", &unit])?;
        run("10s", "systemctl", &["is-active", "--quiet", &unit])?;
        Ok(())
    })();
    if let Err(error) = update {
        write(&path, &saved_policy).context("restore the previous bridge policy")?;
        write(&dns_path, &saved_dns).context("restore the previous DHCP configuration")?;
        apply_rules(&previous.render()?, false).context("restore the previous bridge rules")?;
        run("25s", "systemctl", &["restart", &unit])
            .context("restart DHCP with the previous policy")?;
        return Err(error);
    }
    Ok(())
}

pub fn isolated_bridge_lease(bridge: &str, mac: &str) -> Result<Option<Ipv4Addr>> {
    ensure!(
        bridge.starts_with("vmo_") && safe_interface(bridge) && safe_mac(mac),
        "invalid managed port"
    );
    let root = Path::new("/var/lib/vmotter/isolated-network").join(bridge);
    let policy: BridgePolicy =
        serde_json::from_reader(std::fs::File::open(root.join("policy.json"))?)?;
    let reservation = policy
        .ports
        .iter()
        .find(|port| port.mac.eq_ignore_ascii_case(mac))
        .context("MAC has no active DHCP reservation")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let leases = match std::fs::read_to_string(root.join("leases")) {
        Ok(leases) => leases,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(leases
        .lines()
        .any(|line| {
            let mut fields = line.split_whitespace();
            let expires = fields.next().and_then(|field| field.parse::<u64>().ok());
            let client = fields.next();
            let address = fields
                .next()
                .and_then(|field| field.parse::<Ipv4Addr>().ok());
            expires.is_some_and(|time| time > now)
                && client.is_some_and(|client| client.eq_ignore_ascii_case(mac))
                && address == Some(reservation.address)
        })
        .then_some(reservation.address))
}

pub(crate) fn apply_rules(input: &str, check: bool) -> Result<()> {
    let mut rules = tempfile::NamedTempFile::new()?;
    rules.write_all(input.as_bytes())?;
    rules.flush()?;
    let path = rules
        .path()
        .to_str()
        .context("invalid nftables file path")?;
    crate::inventory::run("10s", "nft", &["--check", "--file", path])?;
    if !check {
        crate::inventory::run("10s", "nft", &["--file", path])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dhcp_uses_the_namespace_veth_and_cannot_use_a_guest_port() {
        let mut policy: BridgePolicy = serde_json::from_value(serde_json::json!({
            "bridge": "vmo_test",
            "dhcp": { "gateway": "10.64.0.1", "prefix": 29, "mac": "02:00:00:00:00:01" },
            "ports": [{ "interface": "vmp_test", "address": "10.64.0.2", "mac": "02:00:00:00:00:02" }],
            "flows": []
        })).unwrap();
        let rules = policy.render().unwrap();
        assert!(policy.dnsmasq().unwrap().starts_with("interface=svc0\n"));
        assert!(rules.lines().any(
            |line| line.contains("iifname \"vmp_test\" oifname \"vms_test\"")
                && line.contains("udp sport 68 udp dport 67 accept")
        ));
        assert!(rules.lines().any(
            |line| line.contains("iifname \"vms_test\" oifname \"vmp_test\"")
                && line.contains("udp sport 67 udp dport 68 accept")
        ));
        policy.ports[0].interface = "vms_test".into();
        assert!(policy.render().is_err());
    }
}
