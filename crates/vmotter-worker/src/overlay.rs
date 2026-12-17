//! Single-site Linux VXLAN on an explicitly approved private underlay.
use crate::{bridge_policy::apply_rules, inventory::run};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, fs::File, net::Ipv4Addr, path::Path};

const IPV4_VXLAN_OVERHEAD: u32 = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    vni: u32,
    bridge: String,
    interface: String,
    underlay: String,
    local: Ipv4Addr,
    port: u16,
    peers: BTreeSet<Ipv4Addr>,
    #[serde(default)]
    cilium: Option<CiliumRouting>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CiliumRouting {
    Native,
    Vxlan,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Mtu {
    underlay: u32,
    guest: u32,
    pod: Option<u32>,
}

fn safe_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}

fn mtu(path: u32, guest_limit: u32, cilium: Option<&CiliumRouting>) -> Result<Mtu> {
    let guest = path
        .checked_sub(IPV4_VXLAN_OVERHEAD)
        .context("underlay MTU cannot carry IPv4 VXLAN")?
        .min(guest_limit);
    let pod = cilium.map(|mode| match mode {
        CiliumRouting::Native => guest,
        CiliumRouting::Vxlan => guest.saturating_sub(IPV4_VXLAN_OVERHEAD),
    });
    ensure!(
        guest >= 576 && pod.is_none_or(|mtu| mtu >= 576),
        "effective IPv4 MTU is too small"
    );
    Ok(Mtu {
        underlay: path,
        guest,
        pod,
    })
}

impl Overlay {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=16_777_215).contains(&self.vni) && self.port > 1023,
            "invalid VNI or private UDP port"
        );
        ensure!(
            self.bridge.starts_with("vmo_")
                && self.interface.starts_with("vmx_")
                && [&self.bridge, &self.interface, &self.underlay]
                    .iter()
                    .all(|name| safe_interface(name))
                && self.underlay != self.bridge
                && self.underlay != self.interface,
            "use a dedicated VMOtter bridge, VXLAN name, and separate underlay"
        );
        ensure!(
            self.local.is_private()
                && (1..=32).contains(&self.peers.len())
                && self
                    .peers
                    .iter()
                    .all(|peer| peer.is_private() && *peer != self.local),
            "declare the approved IPv4 private peer addresses"
        );
        Ok(())
    }

    fn firewall(&self) -> String {
        let name = format!("vmotter_vxlan_{}", self.vni);
        let sources = self
            .peers
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "add table inet {name}\ndelete table inet {name}\ntable inet {name} {{\n\
             chain input {{ type filter hook input priority filter; policy accept;\n\
             ip daddr {local} udp dport {port} @th,96,24 {vni} iifname != \"{device}\" drop\n\
             ip daddr {local} udp dport {port} @th,96,24 {vni} ip saddr != {{ {sources} }} drop\n}}\n}}\n",
            local = self.local,
            port = self.port,
            device = self.underlay,
            vni = self.vni,
        )
    }

    fn measure(&self) -> Result<Mtu> {
        let underlay = link(&self.underlay)?;
        let bridge = link(&self.bridge)?;
        ensure!(
            bridge["linkinfo"]["info_kind"] == "bridge",
            "install the managed Linux bridge first"
        );
        let link_mtu = u32::try_from(underlay["mtu"].as_u64().context("read underlay MTU")?)?;
        let bridge_mtu = u32::try_from(bridge["mtu"].as_u64().context("read bridge MTU")?)?;
        let mut path = link_mtu;
        for peer in &self.peers {
            let peer = peer.to_string();
            let routes: Value =
                serde_json::from_str(&run("5s", "ip", &["-j", "-4", "route", "get", &peer])?)?;
            let route = &routes[0];
            ensure!(
                route["gateway"].is_null()
                    && route["dev"] == self.underlay
                    && route["prefsrc"] == self.local.to_string(),
                "VXLAN peers must be directly attached to the approved underlay"
            );
            if let Some(value) = route["mtu"].as_u64() {
                path = path.min(u32::try_from(value)?);
            }
        }
        let report = mtu(path, bridge_mtu, self.cilium.as_ref())?;
        for peer in &self.peers {
            let payload = path
                .checked_sub(28)
                .context("path cannot fit an IPv4 echo probe")?
                .to_string();
            run(
                "5s",
                "ping",
                &[
                    "-4",
                    "-q",
                    "-c",
                    "1",
                    "-W",
                    "2",
                    "-M",
                    "do",
                    "-I",
                    &self.local.to_string(),
                    "-s",
                    &payload,
                    &peer.to_string(),
                ],
            )
            .with_context(|| format!("underlay MTU {path} was not verified to peer {peer}"))?;
        }
        Ok(report)
    }

    fn validate_installed_link(&self, state: &Value) -> Result<()> {
        let details = &state["linkinfo"]["info_data"];
        ensure!(
            state["ifalias"] == format!("vmotter-vxlan:{}", self.vni)
                && state["master"] == self.bridge
                && state["linkinfo"]["info_kind"] == "vxlan"
                && details["id"] == self.vni
                && details["local"] == self.local.to_string()
                && details["link"] == self.underlay
                && details["port"] == self.port
                && (details["learning"] == false || details["learning"] == "off"),
            "an existing interface does not match the installed VXLAN identity or underlay"
        );
        Ok(())
    }

    fn installed(&self) -> Result<bool> {
        if !Path::new("/sys/class/net").join(&self.interface).exists() {
            return Ok(false);
        }
        self.validate_installed_link(&link(&self.interface)?)?;
        Ok(true)
    }

    fn install(&self, report: &Mtu) -> Result<()> {
        let interface = self.interface.as_str();
        let marker = format!("vmotter-vxlan:{}", self.vni);
        let existing = self.installed()?;
        apply_rules(&self.firewall(), false)?;
        if !existing {
            run(
                "5s",
                "ip",
                &[
                    "link",
                    "add",
                    interface,
                    "type",
                    "vxlan",
                    "id",
                    &self.vni.to_string(),
                    "local",
                    &self.local.to_string(),
                    "dev",
                    &self.underlay,
                    "dstport",
                    &self.port.to_string(),
                    "nolearning",
                ],
            )?;
        }
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let current = match fdb(interface) {
            Ok(value) => value,
            Err(error) => {
                if !existing {
                    run("5s", "ip", &["link", "delete", "dev", interface])?;
                }
                return Err(error);
            }
        };
        let effect = (|| -> Result<()> {
            for peer in current.difference(&self.peers) {
                change_fdb(interface, "del", *peer)?;
                removed.push(*peer);
            }
            for peer in self.peers.difference(&current) {
                change_fdb(interface, "append", *peer)?;
                added.push(*peer);
            }
            run(
                "5s",
                "ip",
                &[
                    "link",
                    "set",
                    "dev",
                    interface,
                    "alias",
                    &marker,
                    "mtu",
                    &report.guest.to_string(),
                    "master",
                    &self.bridge,
                    "up",
                ],
            )?;
            Ok(())
        })();
        if let Err(error) = effect {
            if !existing {
                run("5s", "ip", &["link", "delete", "dev", interface])?;
            } else {
                // Retain the new inbound peer filter after a rollback. Withdrawn peers
                // cannot regain ingress just because updating their FDB failed.
                for peer in added {
                    change_fdb(interface, "del", peer)?;
                }
                for peer in removed {
                    change_fdb(interface, "append", peer)?;
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

fn link(name: &str) -> Result<Value> {
    let links: Value = serde_json::from_str(&run(
        "5s",
        "ip",
        &["-j", "-d", "link", "show", "dev", name],
    )?)?;
    Ok(links
        .as_array()
        .and_then(|links| links.first())
        .context("link not found")?
        .clone())
}

fn fdb(interface: &str) -> Result<BTreeSet<Ipv4Addr>> {
    let state: Value = serde_json::from_str(&run(
        "5s",
        "bridge",
        &["-j", "fdb", "show", "dev", interface],
    )?)?;
    Ok(state
        .as_array()
        .context("read the VXLAN forwarding database")?
        .iter()
        .filter_map(|entry| {
            (entry["mac"] == "00:00:00:00:00:00")
                .then(|| entry["dst"].as_str()?.parse().ok())
                .flatten()
        })
        .collect())
}

fn change_fdb(interface: &str, action: &str, address: Ipv4Addr) -> Result<()> {
    run(
        "5s",
        "bridge",
        &[
            "fdb",
            action,
            "00:00:00:00:00:00",
            "dev",
            interface,
            "dst",
            &address.to_string(),
            "self",
            "permanent",
        ],
    )?;
    Ok(())
}

pub fn configure_overlay(path: &Path, check: bool) -> Result<Mtu> {
    let overlay: Overlay = serde_json::from_reader(File::open(path)?)?;
    overlay.validate()?;
    let report = overlay.measure()?;
    apply_rules(&overlay.firewall(), true)?;
    if check {
        overlay.installed()?;
    } else {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(format!("/run/vmotter-vxlan-{}.lock", overlay.vni))?;
        lock.lock()?;
        overlay.install(&report)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_nested_mtu_by_the_observed_path_and_existing_bridge_mtu() {
        assert_eq!(
            mtu(1500, 1450, Some(&CiliumRouting::Vxlan)).unwrap(),
            Mtu {
                underlay: 1500,
                guest: 1450,
                pod: Some(1400)
            }
        );
        assert_eq!(
            mtu(1492, 1450, Some(&CiliumRouting::Vxlan)).unwrap().pod,
            Some(1392)
        );
        assert_eq!(
            mtu(9000, 1450, Some(&CiliumRouting::Native)).unwrap().pod,
            Some(1450)
        );
        assert!(mtu(600, 1500, Some(&CiliumRouting::Vxlan)).is_err());
    }

    #[test]
    fn assigns_only_explicit_peers_on_a_dedicated_underlay() {
        let mut overlay: Overlay = serde_json::from_value(serde_json::json!({
            "vni":1001,"bridge":"vmo_test","interface":"vmx_test","underlay":"enp2s0",
            "local":"192.168.10.1","port":4789,"peers":["192.168.10.2"],
        }))
        .unwrap();
        overlay.validate().unwrap();
        let mut installed = serde_json::json!({
            "ifalias": "vmotter-vxlan:1001", "master": "vmo_test",
            "linkinfo": {"info_kind": "vxlan", "info_data": {
                "id": 1001, "local": "192.168.10.1", "link": "enp2s0", "port": 4789, "learning": false
            }}
        });
        overlay.validate_installed_link(&installed).unwrap();
        installed["linkinfo"]["info_data"]["link"] = "enp3s0".into();
        assert!(overlay.validate_installed_link(&installed).is_err());
        let rules = overlay.firewall();
        assert!(rules.contains("@th,96,24 1001 ip saddr != { 192.168.10.2 } drop"));
        overlay.peers.insert("8.8.8.8".parse().unwrap());
        assert!(overlay.validate().is_err());
    }
}
