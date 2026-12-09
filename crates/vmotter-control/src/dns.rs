use crate::jobs;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    net::Ipv4Addr,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DnsConfig {
    pub(crate) suffix: String,
    leases: PathBuf,
    hosts: PathBuf,
}

impl DnsConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.suffix.len() <= 190
                && self.suffix.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && label.as_bytes()[0].is_ascii_alphanumeric()
                        && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                }),
            "invalid DNS suffix"
        );
        ensure!(
            self.leases.is_absolute()
                && self.hosts.is_absolute()
                && self.leases != self.hosts
                && self.hosts.parent().is_some_and(|path| path.is_dir()),
            "use a lease file and existing DNS output directory"
        );
        Ok(())
    }

    pub(crate) fn published(&self) -> Result<HashMap<String, Ipv4Addr>> {
        match fs::read_to_string(&self.hosts) {
            Ok(contents) => Ok(contents
                .lines()
                .filter_map(|line| {
                    let (address, name) = line.split_once(' ')?;
                    Some((name.to_owned(), address.parse().ok()?))
                })
                .collect()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(HashMap::new()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn reconcile(&self) -> Result<()> {
        let leases = fs::read_to_string(&self.leases).context("read the DHCP lease file")?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let instances = jobs::created_instances()?;
        let output = records(&self.suffix, &leases, &instances, now);
        match fs::read_to_string(&self.hosts) {
            Ok(current) if current == output => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let temporary = self
            .hosts
            .parent()
            .context("locate the DNS output directory")?
            .join(format!(".vmotter-{}", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let written = file
            .write_all(output.as_bytes())
            .and_then(|()| fs::rename(&temporary, &self.hosts));
        if written.is_err() {
            let _ = fs::remove_file(temporary);
        }
        written.context("write the internal DNS hosts file")
    }
}

fn records(suffix: &str, leases: &str, instances: &[Value], now: u64) -> String {
    let leases: HashMap<_, _> = leases
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let expiry: u64 = fields.next()?.parse().ok()?;
            let mac = fields.next()?.to_ascii_lowercase();
            let address: Ipv4Addr = fields.next()?.parse().ok()?;
            (expiry > now || expiry == 0).then_some((mac, address))
        })
        .collect();
    let entries: BTreeMap<_, _> = instances
        .iter()
        .filter_map(|instance| {
            let id = Uuid::parse_str(instance["id"].as_str()?).ok()?;
            let mac = instance["private_mac"].as_str()?.to_ascii_lowercase();
            Some((id, leases.get(&mac)?))
        })
        .collect();
    let mut output = String::from("# Managed by VMOtter\n");
    for (id, address) in entries {
        output.push_str(&format!("{address} cloud.private.{id}.{suffix}\n"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tracks_a_changed_lease_and_removes_expired_addresses() {
        let id = "12c59dd2-0797-4dc6-b86a-216bb9101528";
        let instances = [json!({"id": id, "private_mac": "52:54:00:AA:BB:CC"})];
        let leases = "100 52:54:00:aa:bb:cc 192.0.2.10 worker *";
        assert!(
            records("example.com", leases, &instances, 99)
                .contains(&format!("192.0.2.10 cloud.private.{id}.example.com"))
        );
        assert!(
            records(
                "example.com",
                &leases.replace("192.0.2.10", "192.0.2.11"),
                &instances,
                99
            )
            .contains("192.0.2.11")
        );
        assert_eq!(
            records("example.com", leases, &instances, 100),
            "# Managed by VMOtter\n"
        );
    }
}
