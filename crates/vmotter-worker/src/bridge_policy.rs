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
    #[serde(default)]
    overlay: Option<String>,
    #[serde(default)]
    overlay_vni: Option<u32>,
    #[serde(default)]
    gateway_via_overlay: bool,
    ports: Vec<Port>,
    flows: Vec<Flow>,
    #[serde(default)]
    gateway_ports: Vec<GatewayPort>,
    #[serde(default, alias = "http_ports")]
    service_ports: Vec<GatewayPort>,
    #[serde(default)]
    dhcp: Option<Dhcp>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Dhcp {
    gateway: Ipv4Addr,
    prefix: u8,
    mac: String,
    server: Option<DhcpServer>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct DhcpServer {
    address: Ipv4Addr,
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
    #[serde(default)]
    remote: bool,
    #[serde(default)]
    vks: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GatewayPort {
    destination: String,
    port: u16,
    until: u64,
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
        ensure!(
            self.overlay
                .as_ref()
                .is_none_or(|name| name.starts_with("vmx_") && safe_interface(name))
                && self.overlay_vni.is_none_or(|vni| {
                    self.overlay.is_some() && (1..=16_777_215).contains(&vni)
                })
                && (!self.gateway_via_overlay || (self.overlay.is_some() && self.dhcp.is_some()))
                && self.gateway_ports.len() + self.service_ports.len() <= 256
                && ((self.gateway_ports.is_empty() && self.service_ports.is_empty()) || self.gateway_via_overlay),
            "invalid bridge overlay policy"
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
                    && self.overlay.as_ref() != Some(&port.interface)
                    && (!port.remote || self.overlay.is_some())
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
            if let Some(server) = &dhcp.server {
                let address = u32::from(server.address);
                ensure!(self.gateway_via_overlay && address > gateway && address < broadcast
                    && !addresses.contains(&server.address) && safe_mac(&server.mac)
                    && macs.insert(server.mac.to_ascii_lowercase()),
                    "invalid or duplicate dedicated DHCP server");
            }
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
        self.gateway_set(&mut rules)?;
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
        self.gateway_rules(&mut rules)?;
        for port in self.ports.iter().filter(|port| port.vks) {
            writeln!(
                rules,
                "meta ibrname \"{}\" meta obrname \"{}\" oifname \"{}\" ether daddr {} meta l4proto {{ tcp, udp }} th dport 30000-32767 drop",
                self.bridge, self.bridge, self.wire_interface(port), port.mac
            )?;
        }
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
            ensure!(
                !(src.remote && dst.remote),
                "a forwarded security rule must have a local endpoint"
            );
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
                    self.wire_interface(sender),
                    self.wire_interface(receiver),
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
                self.wire_interface(src),
                self.wire_interface(dst),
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
                self.wire_interface(dst),
                self.wire_interface(src),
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
        if self.gateway_via_overlay {
            return self.overlay.clone().unwrap_or_default();
        }
        format!("vms_{}", self.bridge.strip_prefix("vmo_").unwrap_or(""))
    }

    fn wire_interface<'a>(&'a self, port: &'a Port) -> &'a str {
        if port.remote {
            self.overlay.as_deref().expect("validated overlay")
        } else {
            &port.interface
        }
    }

    // The Edge may itself host a worker. Keep its gateway bridge outside the
    // worker filter and verify the dedicated veth pair leads to this exact VNI.
    fn verify_overlay_link(&self, state: &serde_json::Value) -> Result<()> {
        if state["linkinfo"]["info_kind"] == "veth" {
            let vni = self.overlay_vni.filter(|n| (1..=16_777_215).contains(n))
                .context("local Edge attachment requires a VNI")?;
            let local = format!("vmx_p{vni}");
            let peer = format!("vme_p{vni}");
            let read_link = |name: &str| -> Result<serde_json::Value> {
                let json = crate::inventory::run("5s", "ip", &["-j", "-d", "link", "show", "dev", name])?;
                Ok(serde_json::from_str::<Vec<serde_json::Value>>(&json)?.pop().context("missing link")?)
            };
            let remote = read_link(&peer)?;
            let vxlan = read_link(&format!("vmx_{vni}"))?;
            let index = |name: &str| -> Result<u64> {
                Ok(std::fs::read_to_string(format!("/sys/class/net/{name}/iflink"))?.trim().parse()?)
            };
            ensure!(state["ifindex"] == index(&peer)? && remote["ifindex"] == index(&local)?,
                "Edge patch ports are not paired");
            return self.verify_patch(state, &remote, &vxlan, vni);
        }
        self.verify_vxlan(state, &self.bridge)
    }

    fn verify_patch(&self, local: &serde_json::Value, peer: &serde_json::Value,
                    vxlan: &serde_json::Value, vni: u32) -> Result<()> {
        let edge = format!("vmo_{vni}");
        ensure!(self.bridge != edge && local["master"] == self.bridge
            && local["ifname"] == format!("vmx_p{vni}")
            && local["ifalias"] == format!("vmotter-patch:{vni}")
            && peer["ifalias"] == format!("vmotter-edge:{vni}")
            && peer["master"] == edge && peer["linkinfo"]["info_kind"] == "veth"
            && local["mtu"] == peer["mtu"] && peer["mtu"] == vxlan["mtu"],
            "untrusted local Edge attachment");
        self.verify_vxlan(vxlan, &edge)
    }

    fn verify_vxlan(&self, state: &serde_json::Value, bridge: &str) -> Result<()> {
        let vni = state["linkinfo"]["info_data"]["id"]
            .as_u64()
            .filter(|vni| (1..=16_777_215).contains(vni))
            .context("the VXLAN interface has no usable VNI")?;
        ensure!(
            state["linkinfo"]["info_kind"] == "vxlan"
                && state["master"] == bridge
                && state["ifalias"] == format!("vmotter-vxlan:{vni}")
                && self.overlay_vni.is_none_or(|expected| u64::from(expected) == vni),
            "the installed VXLAN does not match the managed subnet bridge and VNI"
        );
        Ok(())
    }

    fn gateway_rules(&self, rules: &mut String) -> Result<()> {
        if self.gateway_ports.is_empty() && self.service_ports.is_empty() {
            return Ok(());
        }
        let gateway = self.dhcp.as_ref().context("gateway identity is missing")?;
        let service = self.service_port();
        for (entry, vks) in self.gateway_ports.iter().map(|entry| (entry, true))
            .chain(self.service_ports.iter().map(|entry| (entry, false)))
        {
            ensure!(entry.port != 0 && (!vks || (30000..=32767).contains(&entry.port)),
                "invalid Edge backend port");
            let destination = self
                .ports
                .iter()
                .find(|port| port.interface == entry.destination && !port.remote && port.vks == vks)
                .context("the Edge backend must belong to a local reserved NIC of the expected kind")?;
            writeln!(
                rules,
                "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" iifname \"{service}\" oifname \"{tap}\" ether saddr {edge_mac} ether daddr {mac} ip saddr {edge} ip daddr {ip} tcp dport {port} ct direction original ct state new oifname . tcp dport @gateway_lease accept",
                bridge = self.bridge,
                tap = destination.interface,
                edge_mac = gateway.mac,
                mac = destination.mac,
                edge = gateway.gateway,
                ip = destination.address,
                port = entry.port,
            )?;
            writeln!(
                rules,
                "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" iifname \"{service}\" oifname \"{tap}\" ether saddr {edge_mac} ether daddr {mac} ip saddr {edge} ip daddr {ip} tcp dport {port} ct direction original ct state established accept",
                bridge = self.bridge,
                tap = destination.interface,
                edge_mac = gateway.mac,
                mac = destination.mac,
                edge = gateway.gateway,
                ip = destination.address,
                port = entry.port,
            )?;
            writeln!(
                rules,
                "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" iifname \"{tap}\" oifname \"{service}\" ether saddr {mac} ether daddr {edge_mac} ip saddr {ip} ip daddr {edge} tcp sport {port} ct direction reply ct state established accept",
                bridge = self.bridge,
                tap = destination.interface,
                edge_mac = gateway.mac,
                mac = destination.mac,
                edge = gateway.gateway,
                ip = destination.address,
                port = entry.port,
            )?;
            if vks {
                writeln!(
                    rules,
                    "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" oifname \"{tap}\" tcp dport {port} drop",
                bridge = self.bridge,
                tap = destination.interface,
                    port = entry.port,
                )?;
            }
        }
        Ok(())
    }

    fn gateway_set(&self, rules: &mut String) -> Result<()> {
        if self.gateway_ports.is_empty() && self.service_ports.is_empty() { return Ok(()); }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
        let mut elements = std::collections::BTreeMap::new();
        for entry in self.gateway_ports.iter().chain(&self.service_ports) {
            ensure!(safe_interface(&entry.destination), "invalid gateway interface");
            if let Some(seconds) = entry.until.checked_sub(now).filter(|seconds| (1..=65).contains(seconds)) {
                elements.insert((&entry.destination, entry.port), seconds);
            }
        }
        writeln!(rules, "set gateway_lease {{ type ifname . inet_service; flags timeout;")?;
        if !elements.is_empty() {
            let entries = elements.into_iter().map(|((tap, port), seconds)| {
                format!("\"{tap}\" . {port} timeout {seconds}s")
            }).collect::<Vec<_>>().join(", ");
            writeln!(rules, "elements = {{ {entries} }}")?;
        }
        writeln!(rules, "}}")?;
        Ok(())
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
        } in self.ports.iter().filter(|port| !port.remote)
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
            let (server_ip, server_mac) = dhcp.server.as_ref()
                .map_or((gateway, gateway_mac), |server| (server.address, &server.mac));
            let server_response = format!(
                "meta ibrname \"{bridge}\" meta obrname \"{bridge}\" iifname \"{service}\" oifname \"{interface}\" ether saddr {server_mac}"
            );
            writeln!(
                rules,
                "{request} ether daddr {{ {server_mac}, ff:ff:ff:ff:ff:ff }} ip saddr {{ 0.0.0.0, {address} }} ip daddr {{ {server_ip}, 255.255.255.255 }} udp sport 68 udp dport 67 accept"
            )?;
            writeln!(
                rules,
                "{server_response} ether daddr {{ {mac}, ff:ff:ff:ff:ff:ff }} ip saddr {server_ip} ip daddr {{ {address}, 255.255.255.255 }} udp sport 67 udp dport 68 accept"
            )?;
            if dhcp.server.is_some() {
                writeln!(rules, "{request} ether daddr {{ {server_mac}, ff:ff:ff:ff:ff:ff }} arp saddr ether {mac} arp saddr ip {address} arp daddr ip {server_ip} accept")?;
                writeln!(rules, "{server_response} ether daddr {{ {mac}, ff:ff:ff:ff:ff:ff }} arp saddr ether {server_mac} arp saddr ip {server_ip} arp daddr ip {address} accept")?;
            }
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
            if self.gateway_via_overlay {
                // The bridge verifies the guest and the next hop. Only Edge may
                // decide whether the packet can enter an external network.
                writeln!(
                    rules,
                    "{request} ether daddr {gateway_mac} ip saddr {address} ct direction original ct state {{ new, established }} accept"
                )?;
                writeln!(
                    rules,
                    "{response} ether daddr {mac} ip daddr {address} ct direction reply ct state {{ established, related }} accept"
                )?;
            }
        }
        Ok(())
    }

    fn dnsmasq(&self) -> Result<String> {
        self.validate()?;
        ensure!(
            !self.gateway_via_overlay && self.ports.iter().all(|port| !port.remote),
            "DHCP on a multi-host bridge is owned by Edge"
        );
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u64>,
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
        .find(|port| port.interface == interface && !port.remote)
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
    if policy.gateway_via_overlay {
        let state = crate::inventory::run(
            "10s",
            "ip",
            &["-json", "-details", "link", "show", "dev", &service],
        )?;
        let state: serde_json::Value = serde_json::from_str(&state)?;
        policy.verify_overlay_link(&state[0])?;
        let host_ips = crate::inventory::run(
            "10s",
            "ip",
            &["-4", "-o", "address", "show", "dev", &policy.bridge],
        )?;
        ensure!(
            host_ips.trim().is_empty(),
            "a Worker bridge must not own the Edge gateway address"
        );
        let mtu = state[0]["mtu"].as_u64().filter(|mtu| (576..=65535).contains(mtu))
            .context("the VXLAN interface has no usable MTU")?;
        return Ok((
            Attachment {
                bridge: policy.bridge,
                interface: port.interface.clone(),
                mac: port.mac.to_ascii_lowercase(),
                mtu: Some(mtu),
            },
            rules,
        ));
    }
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
            mtu: None,
        },
        rules,
    ))
}

pub fn apply_bridge_policy(path: &Path, check: bool) -> Result<()> {
    apply_rules(&render_bridge_policy(path)?, check)
}

pub(crate) fn restore_attachment(expected: &Attachment) -> Result<()> {
    let bridge = &expected.bridge;
    ensure!(bridge.starts_with("vmo_") && safe_interface(bridge), "invalid managed bridge");
    let root = Path::new("/var/lib/vmotter/isolated-network").join(bridge);
    ensure!(!root.is_symlink(), "managed bridge directory cannot be a symlink");
    let lock = std::fs::OpenOptions::new().write(true).open(root.join("sync.lock"))?;
    lock.lock()?;
    let path = root.join("policy.json");
    ensure!(!path.is_symlink(), "managed bridge policy cannot be a symlink");
    let (current, rules) = prepare_attachment(&path, &expected.interface)?;
    ensure!(
        current.bridge == expected.bridge && current.mac.eq_ignore_ascii_case(&expected.mac),
        "the active network policy lacks the reserved VM NIC"
    );
    ensure!(
        expected.mtu.is_none_or(|mtu| current.mtu == Some(mtu)),
        "the active VXLAN MTU differs from the guest's recorded MTU"
    );
    if current.mtu.is_none() {
        let unit = format!("vmotter-isolated-{bridge}.service");
        crate::inventory::run("10s", "systemctl", &["is-active", "--quiet", &unit])?;
    }
    apply_rules(&rules, false)
}

pub fn sync_overlay_bridge(bridge: &str, input: impl Read) -> Result<()> {
    ensure!(bridge.starts_with("vmo_") && safe_interface(bridge), "invalid managed bridge");
    let mut bytes = Vec::new();
    input.take(524_289).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 524_288, "managed bridge policy exceeds the input limit");
    let policy: BridgePolicy = serde_json::from_slice(&bytes)?;
    ensure!(policy.bridge == bridge && policy.gateway_via_overlay, "expected a managed Edge-owned bridge policy");
    let overlay = policy.overlay.as_deref().context("missing VXLAN policy interface")?;
    let state: serde_json::Value = serde_json::from_str(&crate::inventory::run("5s", "ip", &[
        "-j", "-d", "link", "show", "dev", overlay,
    ])?)?;
    policy.verify_overlay_link(&state[0])?;
    let root = Path::new("/var/lib/vmotter/isolated-network").join(bridge);
    ensure!(!root.is_symlink(), "managed bridge directory cannot be a symlink");
    std::fs::create_dir_all(&root)?;
    ensure!(!root.join("dnsmasq.conf").exists(), "the Worker cannot run DHCP for an Edge-managed bridge");
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(root.join("sync.lock"))?;
    lock.lock()?;
    let path = root.join("policy.json");
    ensure!(!path.is_symlink(), "managed bridge policy cannot be a symlink");
    let mut candidate = tempfile::NamedTempFile::new_in(&root)?;
    candidate.write_all(&bytes)?;
    candidate.as_file().sync_all()?;
    apply_rules(&policy.render()?, false)?;
    if let Err(error) = candidate.persist(&path) {
        if path.is_file() {
            apply_bridge_policy(&path, false).context("restore the previous overlay port policy")?;
        }
        return Err(error.into());
    }
    Ok(())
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
    fn overlay_flows_pin_endpoint_identities_and_nodeport_is_reachable_only_from_edge() {
        let mut policy: BridgePolicy = serde_json::from_value(serde_json::json!({
            "bridge":"vmo_demo", "overlay":"vmx_demo", "overlay_vni":4096, "gateway_via_overlay":true,
            "dhcp":{"gateway":"172.30.1.1","prefix":24,"mac":"02:00:00:00:00:01"},
            "ports":[
                {"interface":"vmp_local","address":"172.30.1.2","mac":"02:00:00:00:00:02","vks":true},
                {"interface":"vmp_remote","address":"172.30.1.3","mac":"02:00:00:00:00:03","remote":true}
            ],
            "flows":[{"source":"vmp_remote","destination":"vmp_local","protocol":"tcp","port":443}],
            "gateway_ports":[{"destination":"vmp_local","port":31872,"until":0}]
        })).unwrap();
        let rendered = policy.render().unwrap();
        assert!(rendered.lines().any(|line| {
            line.contains("iifname \"vmx_demo\" oifname \"vmp_local\"")
                && line.contains("ip saddr 172.30.1.3 ip daddr 172.30.1.2 tcp dport 443")
        }));
        assert!(
            rendered
                .lines()
                .filter(|line| line.contains("tcp dport 31872") && line.ends_with("accept"))
                .all(|line| line.contains("ether saddr 02:00:00:00:00:01")
                    && line.contains("ip saddr 172.30.1.1"))
        );
        assert!(rendered.contains("tcp dport 31872 ct direction original ct state new oifname . tcp dport @gateway_lease accept"));
        assert!(rendered.contains("tcp dport 31872 ct direction original ct state established accept"));
        assert!(rendered.contains("tcp sport 31872 ct direction reply ct state established accept"));
        assert!(rendered.contains("tcp dport 31872 drop"));
        assert!(!rendered.contains("elements ="));
        assert!(rendered.contains("th dport 30000-32767 drop"));
        assert!(!rendered.contains("vmp_remote\""));
        assert!(rendered.lines().any(|line| {
            line.contains("iifname \"vmp_local\" oifname \"vmx_demo\" ether saddr 02:00:00:00:00:02")
                && line.contains("ether daddr 02:00:00:00:00:01 ip saddr 172.30.1.2 ct direction original")
        }));
        let mut link = serde_json::json!({
            "ifalias":"vmotter-vxlan:4096","master":"vmo_demo",
            "linkinfo":{"info_kind":"vxlan","info_data":{"id":4096}}
        });
        policy.verify_overlay_link(&link).unwrap();
        let local = serde_json::json!({"ifname":"vmx_p4096","master":"vmo_demo","ifalias":"vmotter-patch:4096","mtu":1450});
        let mut peer = serde_json::json!({"master":"vmo_4096","ifalias":"vmotter-edge:4096","linkinfo":{"info_kind":"veth"},"mtu":1450});
        let mut edge = link.clone();
        edge["master"] = "vmo_4096".into();
        edge["mtu"] = 1450.into();
        policy.verify_patch(&local, &peer, &edge, 4096).unwrap();
        peer["master"] = "vmo_4097".into();
        assert!(policy.verify_patch(&local, &peer, &edge, 4096).is_err());
        link["ifalias"] = "vmotter-vxlan:4097".into();
        link["linkinfo"]["info_data"]["id"] = 4097.into();
        assert!(policy.verify_overlay_link(&link).is_err());
        assert!(policy.dnsmasq().is_err());
        policy.dhcp.as_mut().unwrap().server = Some(DhcpServer {
            address: "172.30.1.4".parse().unwrap(),
            mac: "02:00:00:00:00:04".into(),
        });
        let isolated = policy.render().unwrap();
        assert!(isolated.lines().any(|line| line.contains("ether saddr 02:00:00:00:00:04")
            && line.contains("ip saddr 172.30.1.4") && line.contains("udp sport 67 udp dport 68")));
        assert!(isolated.contains("arp saddr ip 172.30.1.4 arp daddr ip 172.30.1.2 accept"));
        assert!(isolated.contains("ip daddr 172.30.1.1 udp dport 53"));
        policy.dhcp.as_mut().unwrap().server.as_mut().unwrap().address = "172.30.1.2".parse().unwrap();
        assert!(policy.render().is_err());
    }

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
        assert!(!rules.contains("ct direction original"));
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
