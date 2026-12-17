use crate::{edge, jobs};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(crate) struct ActiveLease {
    pub(crate) address: Ipv4Addr,
    pub(crate) expires_at: u64,
}

pub(crate) fn reserved_address(path: &Path, vm: Uuid, mac: &str) -> Result<Option<Ipv4Addr>> {
    let lease_data = fs::read_to_string(path)?;
    let instance = serde_json::json!({"id":vm,"private_mac":mac});
    Ok(management_leases(&lease_data, &[instance], crate::clock::epoch_seconds()?)?
        .get(&vm).map(|lease| lease.address))
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct LibvirtLease {
    ip_address: IpAddr,
    mac_address: Option<String>,
    expiry_time: u64,
}

fn management_leases(data: &str, instances: &[Value], now: u64) -> Result<HashMap<Uuid, ActiveLease>> {
    if !data.trim_start().starts_with('[') {
        return Ok(active_leases(data, instances, now));
    }
    let records: Vec<LibvirtLease> = serde_json::from_str(data).context("read the libvirt DHCP lease status")?;
    let leases = records.iter().filter_map(|lease| {
        let IpAddr::V4(address) = lease.ip_address else { return None };
        let mac = lease.mac_address.as_deref()?;
        (lease.expiry_time == 0 || lease.expiry_time > now).then_some((mac, address, lease.expiry_time))
    });
    Ok(resolve_leases(leases, instances))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DnsConfig {
    pub(crate) suffix: String,
    leases: PathBuf,
    hosts: PathBuf,
    #[serde(default)]
    pub(crate) load_balancer_address: Option<Ipv4Addr>,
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
        ensure!(
            self.load_balancer_address
                .is_none_or(|address| address.is_private()),
            "use a private load balancer address"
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

    pub(crate) fn active_addresses(&self) -> Result<HashMap<Uuid, Ipv4Addr>> {
        Ok(self
            .active_leases()?
            .into_iter()
            .map(|(id, lease)| (id, lease.address))
            .collect())
    }

    pub(crate) fn active_leases(&self) -> Result<HashMap<Uuid, ActiveLease>> {
        let (leases, now) = self.lease_snapshot()?;
        Ok(active_leases(&leases, &jobs::created_instances()?, now))
    }

    pub(crate) fn lease_availability(&self, range: Option<[Ipv4Addr; 2]>) -> Result<Option<u32>> {
        let (leases, now) = self.lease_snapshot()?;
        let Some([start, end]) = range else {
            return Ok(None);
        };
        let assigned = unexpired_leases(&leases, now)
            .map(|(_, address, _)| address)
            .filter(|address| (start..=end).contains(address))
            .collect::<HashSet<_>>();
        Ok(Some(
            u32::from(end) - u32::from(start) + 1 - assigned.len() as u32,
        ))
    }

    pub(crate) fn reconcile(&self) -> Result<()> {
        // Lock the destination's sidecar rather than the hosts file inode,
        // which is replaced atomically after every change.
        let filename = self
            .hosts
            .file_name()
            .context("locate the DNS hosts file")?;
        let mut lock_name = std::ffi::OsString::from(".");
        lock_name.push(filename);
        lock_name.push(".lock");
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.hosts.with_file_name(lock_name))
            .context("open the internal DNS hosts lock")?;
        lock.lock().context("lock the internal DNS hosts file")?;
        let (leases, now) = self.lease_snapshot()?;
        let instances = jobs::created_instances()?;
        let mut output = records(&self.suffix, &leases, &instances, now);
        if let Some(address) = self.load_balancer_address {
            let (_, desired) = edge::policy()?;
            for hostname in desired.private_load_balancer_names(&self.suffix) {
                output.push_str(&format!("{address} {hostname}\n"));
            }
        }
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

    fn lease_snapshot(&self) -> Result<(String, u64)> {
        let leases = fs::read_to_string(&self.leases).context("read the DHCP lease file")?;
        let now = crate::clock::epoch_seconds()?;
        Ok((leases, now))
    }
}

fn unexpired_leases(leases: &str, now: u64) -> impl Iterator<Item = (&str, Ipv4Addr, u64)> {
    leases.lines().filter_map(move |line| {
        let mut fields = line.split_whitespace();
        let expiry = fields.next()?.parse::<u64>().ok()?;
        let mac = fields.next()?;
        let address = fields.next()?.parse::<Ipv4Addr>().ok()?;
        (expiry == 0 || expiry > now).then_some((mac, address, expiry))
    })
}

fn active_addresses(leases: &str, instances: &[Value], now: u64) -> HashMap<Uuid, Ipv4Addr> {
    active_leases(leases, instances, now)
        .into_iter()
        .map(|(id, lease)| (id, lease.address))
        .collect()
}

fn active_leases(leases: &str, instances: &[Value], now: u64) -> HashMap<Uuid, ActiveLease> {
    resolve_leases(unexpired_leases(leases, now), instances)
}

fn resolve_leases<'a>(
    leases: impl Iterator<Item = (&'a str, Ipv4Addr, u64)>,
    instances: &[Value],
) -> HashMap<Uuid, ActiveLease> {
    let mut active = HashMap::new();
    let mut owners = HashMap::new();
    for (mac, address, expiry) in leases {
        // dnsmasq may retain an older client ID for the same interface MAC.
        // This deployment offers a uniform lease duration. The latest
        // expiry corresponds to the most recently acquired dynamic lease.
        let order = if expiry == 0 { u64::MAX } else { expiry };
        let mac = mac.to_ascii_lowercase();
        let owner = owners.entry(address).or_insert_with(|| Some(mac.clone()));
        if owner.as_deref() != Some(mac.as_str()) {
            *owner = None;
        }
        let entry = active.entry(mac).or_insert((order, address));
        if entry.0 < order {
            *entry = (order, address);
        }
    }
    let mut instance_by_mac = HashMap::new();
    for (id, mac) in instances.iter().filter_map(|instance| {
        let id = Uuid::parse_str(instance["id"].as_str()?).ok()?;
        let mac = instance["private_mac"].as_str()?.to_ascii_lowercase();
        Some((id, mac))
    }) {
        let owner = instance_by_mac.entry(mac).or_insert(Some(id));
        if *owner != Some(id) {
            *owner = None;
        }
    }
    instance_by_mac
        .into_iter()
        .filter_map(|(mac, id)| {
            let id = id?;
            let &(expires_at, address) = active.get(&mac)?;
            (owners.get(&address)?.as_deref() == Some(mac.as_str())).then_some((
                id,
                ActiveLease {
                    address,
                    expires_at,
                },
            ))
        })
        .collect()
}

fn random_label() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let random = Uuid::new_v4();
    let bytes = random.as_bytes();
    let mut label = String::with_capacity(16);
    // Both slices exclude the UUID version and variant, leaving 80 random bits.
    for chunk in [&bytes[..5], &bytes[9..14]] {
        let bits = chunk
            .iter()
            .fold(0u64, |bits, &byte| (bits << 8) | u64::from(byte));
        for shift in (0..40).step_by(5).rev() {
            label.push(char::from(ALPHABET[((bits >> shift) & 31) as usize]));
        }
    }
    label
}

pub(crate) fn new_labels() -> (String, String) {
    let private = random_label();
    loop {
        let public = random_label();
        if public != private {
            return (private, public);
        }
    }
}

pub(crate) fn valid_region(region: &str) -> bool {
    (1..=32).contains(&region.len())
        && region
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && region
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && region
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(crate) fn private_name(label: &str, region: Option<&str>, suffix: &str) -> String {
    match region {
        Some(region) => format!("{label}.{region}.private.{suffix}"),
        None => format!("{label}.private.{suffix}"),
    }
}

pub(crate) fn public_name(label: &str, region: Option<&str>, zone: &str) -> String {
    match region {
        Some(region) => format!("{label}.{region}.public.{zone}"),
        None => format!("{label}.public.{zone}"),
    }
}

fn records(suffix: &str, leases: &str, instances: &[Value], now: u64) -> String {
    let entries = active_addresses(leases, instances, now);
    let mut records = BTreeMap::new();
    for instance in instances {
        let Some(id) = instance["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            continue;
        };
        let Some(address) = entries.get(&id) else {
            continue;
        };
        if let Some(label) = instance["private_dns_label"].as_str() {
            let region = instance["dns_region"].as_str();
            records.insert(private_name(label, region, suffix), address);
            if region.is_some() {
                records.insert(private_name(label, None, suffix), address);
            }
        }
        if let Some(legacy_alias) = instance["dns_alias"].as_str() {
            records
                .entry(private_name(legacy_alias, None, suffix))
                .or_insert(address);
        }
    }

    let mut output = String::from("# Managed by VMOtter\n");
    for (name, address) in records {
        output.push_str(&format!("{address} {name}\n"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_libvirt_ipv4_management_leases_without_inheriting_expired_or_ambiguous_addresses() -> Result<()> {
        let vm = Uuid::new_v4();
        let instances = [json!({"id": vm, "private_mac": "52:54:00:AA:BB:CC"})];
        let mut records = json!([
            {"ip-address": "192.168.171.28", "mac-address": "52:54:00:aa:bb:cc", "expiry-time": 100},
            {"ip-address": "192.168.171.29", "mac-address": "52:54:00:aa:bb:cc", "expiry-time": 120,
             "hostname": "worker", "client-id": "01:52:54:00:aa:bb:cc"},
            {"ip-address": "fd00::29", "expiry-time": 130, "iaid": "5"}
        ]);
        let leases = management_leases(&records.to_string(), &instances, 100)?;
        assert_eq!(leases[&vm].address, Ipv4Addr::new(192, 168, 171, 29));
        assert_eq!(leases[&vm].expires_at, 120);
        assert!(management_leases(&records.to_string(), &instances, 120)?.is_empty());
        records.as_array_mut().unwrap().push(json!({
            "ip-address": "192.168.171.29", "mac-address": "52:54:00:aa:bb:dd", "expiry-time": 130
        }));
        assert!(management_leases(&records.to_string(), &instances, 100)?.is_empty());
        assert!(management_leases("[", &instances, 100).is_err());
        Ok(())
    }

    #[test]
    fn tracks_a_changed_lease_and_removes_expired_addresses() {
        let id = "12c59dd2-0797-4dc6-b86a-216bb9101528";
        let label = "c1f44ecc339a4eec";
        let instances = [json!({
            "id": id, "private_dns_label": label, "dns_region": "seoul", "private_mac": "52:54:00:AA:BB:CC"
        })];
        let leases = "100 52:54:00:aa:bb:cc 192.0.2.10 worker *";
        assert!(
            records("example.com", leases, &instances, 99)
                .contains(&format!("192.0.2.10 {label}.seoul.private.example.com"))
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
    #[test]
    fn ignores_addresses_claimed_by_two_live_leases() {
        let id = Uuid::new_v4();
        let instances = [json!({"id": id, "private_mac": "52:54:00:aa:bb:cc"})];
        let leases =
            "110 52:54:00:aa:bb:cc 192.0.2.11 worker *\n100 52:54:00:aa:bb:dd 192.0.2.11 other *";
        assert!(active_addresses(leases, &instances, 99).is_empty());
        assert_eq!(
            active_addresses(leases, &instances, 100)[&id],
            Ipv4Addr::new(192, 0, 2, 11)
        );
    }

    #[test]
    fn prefers_the_newer_lease_when_a_guest_changes_dhcp_client_id() {
        let id = Uuid::new_v4();
        let instances = [json!({"id": id, "private_mac": "52:54:00:aa:bb:cc"})];
        let leases =
            "110 52:54:00:aa:bb:cc 192.0.2.11 worker new\n100 52:54:00:aa:bb:cc 192.0.2.10 * old";
        assert_eq!(
            active_addresses(leases, &instances, 99)[&id],
            Ipv4Addr::new(192, 0, 2, 11)
        );
    }

    #[test]
    fn waits_for_address_reuse_and_does_not_publish_the_previous_owner() {
        let instances = [
            json!({"id": Uuid::new_v4(), "private_mac": "52:54:00:aa:bb:cc", "private_dns_label": "old"}),
            json!({"id": Uuid::new_v4(), "private_mac": "52:54:00:aa:bb:dd", "private_dns_label": "new"}),
        ];
        let leases =
            "100 52:54:00:aa:bb:cc 192.0.2.10 old *\n150 52:54:00:aa:bb:dd 192.0.2.10 new *";
        assert_eq!(
            records("home.arpa", leases, &instances, 99),
            "# Managed by VMOtter\n"
        );
        assert_eq!(
            records("home.arpa", leases, &instances, 100),
            "# Managed by VMOtter\n192.0.2.10 new.private.home.arpa\n"
        );
    }

    #[test]
    fn does_not_assign_one_mac_lease_to_two_instances() {
        let instances = [
            json!({"id": Uuid::new_v4(), "private_mac": "52:54:00:aa:bb:cc"}),
            json!({"id": Uuid::new_v4(), "private_mac": "52:54:00:AA:BB:CC"}),
        ];
        let leases = "100 52:54:00:aa:bb:cc 192.0.2.10 worker *";
        assert!(active_addresses(leases, &instances, 99).is_empty());
    }
}
