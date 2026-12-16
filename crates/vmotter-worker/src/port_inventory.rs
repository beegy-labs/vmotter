use crate::inventory::{run, virsh};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

pub const PORT_PROBE_BATCH: usize = 8;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortCheck {
    pub id: Uuid,
    pub vm_id: Uuid,
    pub bridge: String,
    pub tap: String,
    pub mac: String,
}

fn managed_name(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix)
        && value.len() > prefix.len()
        && value.len() <= 15
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

impl PortCheck {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            managed_name(&self.bridge, "vmo_")
                && managed_name(&self.tap, "vmp_")
                && self.mac.len() == 17
                && self.mac.split(':').count() == 6
                && self.mac.split(':').all(|pair| {
                    pair.len() == 2 && pair.bytes().all(|byte| byte.is_ascii_hexdigit())
                }),
            "invalid managed NIC identity"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Connected,
    Inactive,
    Missing,
    Mismatch,
    Unknown,
}

impl LinkState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Inactive => "inactive",
            Self::Missing => "missing",
            Self::Mismatch => "mismatch",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct PortEvidence {
    pub id: Uuid,
    pub state: LinkState,
}

fn matches_interface(interfaces: &str, check: &PortCheck) -> bool {
    let mut matching = interfaces.lines().filter_map(|line| {
        let mut columns = line.split_whitespace();
        let (tap, kind, bridge, _model, mac) = (
            columns.next()?,
            columns.next()?,
            columns.next()?,
            columns.next()?,
            columns.next()?,
        );
        if !mac.eq_ignore_ascii_case(&check.mac) {
            return None;
        }
        Some(tap == check.tap && kind == "bridge" && bridge == check.bridge)
    });
    matching.next() == Some(true) && matching.next().is_none()
}

fn probe(check: &PortCheck) -> Result<LinkState> {
    let id = check.vm_id.to_string();
    if !matches_interface(&virsh(&["domiflist", &id])?, check) {
        return Ok(LinkState::Mismatch);
    }
    let link = virsh(&["domif-getlink", &id, &check.mac])?;
    if link.split_whitespace().last() != Some("up") {
        return Ok(LinkState::Inactive);
    }
    let interface = run("3s", "ip", &["-j", "link", "show", "dev", &check.tap])?;
    let interfaces: serde_json::Value = serde_json::from_str(&interface)?;
    let interface = &interfaces[0];
    if interface["master"] != check.bridge {
        return Ok(LinkState::Mismatch);
    }
    Ok(
        if interface["flags"]
            .as_array()
            .is_some_and(|flags| flags.iter().any(|flag| flag == "UP"))
        {
            LinkState::Connected
        } else {
            LinkState::Inactive
        },
    )
}

pub fn port_inventory(checks: &[PortCheck]) -> Result<Vec<PortEvidence>> {
    ensure!(checks.len() <= PORT_PROBE_BATCH, "too many NIC checks");
    for check in checks {
        check.validate()?;
    }
    let all = virsh(&["list", "--all", "--uuid"])?;
    let running = virsh(&["list", "--state-running", "--uuid"])?;
    let all: HashSet<_> = all.split_whitespace().collect();
    let running: HashSet<_> = running.split_whitespace().collect();
    Ok(checks
        .iter()
        .map(|check| {
            let id = check.vm_id.to_string();
            let state = if running.contains(id.as_str()) {
                probe(check).unwrap_or(LinkState::Unknown)
            } else if all.contains(id.as_str()) {
                LinkState::Inactive
            } else {
                LinkState::Missing
            };
            PortEvidence {
                id: check.id,
                state,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_mac_on_wrong_or_duplicate_nic_is_not_evidence() {
        let check = PortCheck {
            id: Uuid::nil(),
            vm_id: Uuid::nil(),
            bridge: "vmo_test".into(),
            tap: "vmp_test".into(),
            mac: "02:01:02:03:04:05".into(),
        };
        let row = "vmp_test bridge vmo_test virtio 02:01:02:03:04:05";
        assert!(matches_interface(row, &check));
        assert!(!matches_interface(&row.replace("vmo_test", "br0"), &check));
        assert!(!matches_interface(&format!("{row}\n{row}"), &check));
    }
}
