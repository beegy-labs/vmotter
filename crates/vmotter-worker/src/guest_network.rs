use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Write, net::Ipv4Addr, str::FromStr};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManagementRoute {
    pub to: String,
    pub via: Ipv4Addr,
}

impl ManagementRoute {
    pub fn validate(&self) -> Result<()> {
        let (address, prefix) = ipv4_prefix(&self.to).context("use a canonical management CIDR")?;
        ensure!(
            prefix != 0 && format!("{}/{prefix}", Ipv4Addr::from(address)) == self.to,
            "use a canonical management CIDR without a default route"
        );
        ensure!(
            self.via.is_private(),
            "use a private management IPv4 gateway"
        );
        Ok(())
    }

    pub fn is_covered_by(&self, prefix: &str) -> bool {
        let Some((network, length)) = ipv4_prefix(prefix) else {
            return false;
        };
        let Some((target, target_length)) = ipv4_prefix(&self.to) else {
            return false;
        };
        length <= target_length && network == target & ipv4_mask(length)
    }
}

fn ipv4_prefix(value: &str) -> Option<(u32, u8)> {
    let (address, prefix) = value.split_once('/')?;
    let address = u32::from(address.parse::<Ipv4Addr>().ok()?);
    let prefix: u8 = prefix.parse().ok()?;
    (prefix <= 32 && address & ipv4_mask(prefix) == address).then_some((address, prefix))
}

fn ipv4_mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(u32::from(32 - prefix)).unwrap_or(0)
}

impl FromStr for ManagementRoute {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (to, via) = value
            .split_once('=')
            .context("use CIDR=GATEWAY for management routes")?;
        let route = Self {
            to: to.into(),
            via: via.parse()?,
        };
        route.validate()?;
        Ok(route)
    }
}

impl std::fmt::Display for ManagementRoute {
    fn fmt(&self, format: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(format, "{}={}", self.to, self.via)
    }
}

pub(crate) fn vks_netplan(
    management_mac: &str,
    data_mac: &str,
    mtu: u64,
    routes: &[ManagementRoute],
) -> Result<String> {
    let mut seen = BTreeSet::new();
    ensure!(routes.len() <= 64, "too many management routes");
    let mut network = format!(
        "version: 2\nethernets:\n  management:\n    match: {{macaddress: '{management_mac}'}}\n    set-name: management0\n    accept-ra: false\n    link-local: []\n    dhcp4: true\n    dhcp4-overrides: {{use-routes: false}}\n"
    );
    if !routes.is_empty() {
        network.push_str("    routes:\n");
        for route in routes {
            route.validate()?;
            ensure!(
                seen.insert(&route.to),
                "duplicate management route destination"
            );
            writeln!(
                network,
                "      - to: {}\n        via: {}",
                route.to, route.via
            )?;
        }
    }
    writeln!(
        network,
        "  data:\n    match: {{macaddress: '{data_mac}'}}\n    set-name: data0\n    mtu: {mtu}\n    optional: true\n    accept-ra: false\n    link-local: []\n    dhcp4: true\n    dhcp4-overrides: {{use-dns: false, use-mtu: false}}"
    )?;
    Ok(network)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vks_guest_ignores_management_default_and_preserves_explicit_api_routes() {
        let route: ManagementRoute = "198.51.100.14/32=192.168.20.1".parse().unwrap();
        assert!(route.is_covered_by("198.51.100.0/24"));
        assert!(!route.is_covered_by("198.51.100.128/25"));
        let network = vks_netplan(
            "02:00:00:00:00:01",
            "02:00:00:00:00:02",
            1450,
            &[route.clone()],
        )
        .unwrap();
        let (management, data) = network.split_once("  data:\n").unwrap();
        assert!(management.contains("use-routes: false"));
        assert!(management.contains("to: 198.51.100.14/32\n        via: 192.168.20.1"));
        assert!(data.contains("mtu: 1450"));
        assert!(!management.contains("optional: true"));
        assert!(data.contains("optional: true"));
        assert!(!data.contains("use-routes"));
        assert!(vks_netplan("a", "b", 1450, &[route.clone(), route]).is_err());
        for route in [
            "0.0.0.0/0=192.168.20.1",
            "198.51.100.14/24=192.168.20.1",
            "172.16.0.0/16=198.51.100.1",
        ] {
            assert!(route.parse::<ManagementRoute>().is_err());
        }
    }
}
