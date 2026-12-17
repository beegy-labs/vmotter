use crate::gateway_publication;
use crate::{dns, edge, jobs};
use anyhow::{Context, Result, anyhow, bail, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write,
    net::{IpAddr, Ipv4Addr},
    process::{Command, Stdio},
};
use uuid::Uuid;

const BASE: &str = "https://api.cloudflare.com/client/v4";

pub(crate) struct Integration {
    key: XChaCha20Poly1305,
}

struct Profile {
    owner: Uuid,
    zone: Zone,
    encrypted_token: Vec<u8>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Zone {
    id: String,
    pub(crate) name: String,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct SyncStatus {
    pub(crate) linked: BTreeSet<String>,
    pub(crate) wildcards: Vec<String>,
    problem: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Settings {
    supported: bool,
    zone: Option<Zone>,
    linked: usize,
    wildcards: Vec<String>,
    regional_ingress: BTreeMap<String, IpAddr>,
    problem: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyRequest {
    token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveRequest {
    zone_id: String,
    token: Option<String>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
    result_info: Option<Page>,
}

#[derive(Deserialize)]
struct Page {
    total_pages: Option<u32>,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: String,
    proxied: Option<bool>,
    comment: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum GatewayDns<'a> {
    Tunnel(Uuid),
    Region(&'a str),
}

#[derive(Clone, Copy)]
enum GatewayTarget {
    Tunnel(Uuid),
    Direct(Ipv4Addr),
}

struct DesiredRecord {
    kind: &'static str,
    content: String,
    proxied: bool,
}

pub(crate) fn valid_ingress(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => edge::public_address(address),
        IpAddr::V6(address) => {
            let [a, b, ..] = address.segments();
            a & 0xe000 == 0x2000 && !(a == 0x2001 && b == 0x0db8) && a & 0xfff0 != 0x3ff0
        }
    }
}

impl Integration {
    pub(crate) fn from_env() -> Result<Option<Self>> {
        let Some(path) = env::var_os("VMOTTER_CLOUDFLARE_KEY_FILE") else {
            return Ok(None);
        };
        let key = fs::read(path).context("read the Cloudflare credential key")?;
        let key = XChaCha20Poly1305::new_from_slice(&key)
            .map_err(|_| anyhow!("the Cloudflare credential key must be 32 bytes"))?;
        Ok(Some(Self { key }))
    }

    pub(crate) fn view(integration: Option<&Self>) -> Result<Settings> {
        let row = crate::storage::connect()?.query_one(
            "SELECT zone_id, zone_name, sync_status FROM vmotter.cloudflare_dns WHERE id",
            &[],
        )?;
        let zone = row.get::<_, Option<String>>(0).map(|id| Zone {
            id,
            name: row.get(1),
        });
        let status = if integration.is_some() {
            status_from_value(row.get(2))?
        } else {
            SyncStatus::default()
        };
        Ok(Settings {
            supported: integration.is_some(),
            zone,
            linked: status.linked.len(),
            wildcards: status.wildcards,
            regional_ingress: crate::networking::settings::regional_ingress()?,
            problem: status.problem,
        })
    }

    pub(crate) fn status(&self) -> Result<SyncStatus> {
        load_status(&mut crate::storage::connect()?)
    }

    pub(crate) fn verify(&self, request: VerifyRequest) -> Result<Vec<Zone>> {
        let token = match request.token {
            Some(token) => token,
            None => self.decrypt(
                &profile(&mut crate::storage::connect()?)?.context("enter a Cloudflare API token")?,
            )?,
        };
        zones(&token)
    }

    pub(crate) fn save(&self, request: SaveRequest) -> Result<bool> {
        let Some(mut db) = lock_sync()? else {
            return Ok(false);
        };
        let original = profile(&mut db)?;
        let token = match request.token {
            Some(token) => token,
            None => self.decrypt(original.as_ref().context("enter a Cloudflare API token")?)?,
        };
        let zone = zones(&token)?
            .into_iter()
            .find(|zone| zone.id == request.zone_id)
            .context("select an active zone accessible to the token")?;
        managed_records(&token, &zone, Uuid::nil())
            .context("the token needs DNS access for the selected zone")?;

        let owner: Uuid = db
            .query_one("SELECT owner FROM vmotter.cloudflare_dns WHERE id", &[])?
            .get(0);
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = self
            .key
            .encrypt(
                &nonce,
                Payload {
                    msg: token.as_bytes(),
                    aad: zone.id.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("could not encrypt the Cloudflare token"))?;
        let mut encrypted = nonce.to_vec();
        encrypted.extend(sealed);

        if let Some(original) = &original
            && original.zone.id != zone.id
        {
            let token = self.decrypt(original)?;
            for resource_marker in [marker(original.owner), gateway_marker(original.owner)] {
                for record in records_with_marker(&token, &original.zone, &resource_marker)? {
                    delete(&token, &original.zone, &record)?;
                }
            }
        }

        db.execute(
            "UPDATE vmotter.cloudflare_dns SET zone_id = $1, zone_name = $2, token = $3,
             sync_status = NULL, sync_checked_at = NULL WHERE id AND owner = $4",
            &[&zone.id, &zone.name, &encrypted, &owner],
        )?;
        Ok(true)
    }

    fn decrypt(&self, profile: &Profile) -> Result<String> {
        ensure!(
            profile.encrypted_token.len() > 24,
            "invalid stored Cloudflare credential"
        );
        let (nonce, encrypted) = profile.encrypted_token.split_at(24);
        let plaintext = self
            .key
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: encrypted,
                    aad: profile.zone.id.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("could not decrypt the Cloudflare token"))?;
        String::from_utf8(plaintext).context("invalid stored Cloudflare credential")
    }

    pub(crate) fn sync(
        &self,
        dns_config: Option<&dns::DnsConfig>,
        gateway: Option<GatewayDns<'_>>,
        periodic: bool,
    ) -> Result<()> {
        let Some(mut db) = lock_sync()? else {
            return Ok(());
        };
        if periodic && db.query_one(
            "SELECT COALESCE(sync_checked_at > clock_timestamp() - interval '25 seconds', false)
             FROM vmotter.cloudflare_dns WHERE id",
            &[],
        )?.get::<_, bool>(0) {
            return Ok(());
        }
        let result = self.reconcile(&mut db, dns_config, gateway);
        let status = match &result {
            Ok(status) => serde_json::to_value(status)?,
            Err(_) => {
                let mut last = load_status(&mut db)?;
                last.problem = Some("Cloudflare DNS sync failed.".into());
                serde_json::to_value(last)?
            }
        };
        db.execute(
            "UPDATE vmotter.cloudflare_dns SET sync_status = $1, sync_checked_at = clock_timestamp() WHERE id",
            &[&status],
        )?;
        result.map(|_| ())
    }

    fn reconcile(
        &self,
        db: &mut postgres::Client,
        dns_config: Option<&dns::DnsConfig>,
        gateway: Option<GatewayDns<'_>>,
    ) -> Result<SyncStatus> {
        let Some(profile) = profile(db)? else {
            return Ok(SyncStatus::default());
        };
        let token = self.decrypt(&profile)?;
        let routes = edge::public_ssh_routes()?;
        let mut wanted = BTreeMap::new();
        let regional_addresses = crate::networking::settings::regional_ingress()?;
        for (region, address) in &regional_addresses {
            let kind = if address.is_ipv4() { "A" } else { "AAAA" };
            wanted.insert(
                dns::public_name("*", Some(region), &profile.zone.name),
                DesiredRecord {
                    kind,
                    content: address.to_string(),
                    proxied: false,
                },
            );
        }
        if let (Some(routes), Some(dns_config)) = (&routes, dns_config)
            && !routes.is_empty()
        {
            let addresses = dns_config.active_addresses()?;
            for (vm, label, region) in jobs::dns_targets()? {
                if let Some(address) = routes.get(&vm).filter(|_| addresses.contains_key(&vm)) {
                    wanted.insert(
                        dns::public_name(&label, region.as_deref(), &profile.zone.name),
                        DesiredRecord {
                            kind: "A",
                            content: address.to_string(),
                            proxied: false,
                        },
                    );
                }
            }
        }
        let existing = managed_records(&token, &profile.zone, profile.owner)?;
        let mut active = SyncStatus::default();
        if routes.is_none() {
            active.problem = Some("Waiting for the edge to apply SSH routing.".into());
        }
        for record in &existing {
            if wanted
                .get(&record.name)
                .is_none_or(|desired| desired.kind != record.kind)
                && (routes.is_some() || record.name.starts_with("*.") || record.kind != "A")
            {
                delete(&token, &profile.zone, record)?;
            }
        }
        for (name, desired) in wanted {
            match ensure_record(&token, &profile, &name, &desired) {
                Ok(true) if name.starts_with("*.") => active.wildcards.push(name),
                Ok(true) => {
                    active.linked.insert(name);
                }
                Ok(false) => {
                    active.problem = Some("A DNS name is already in use.".into());
                }
                Err(error) => {
                    eprintln!("VMOtter could not sync Cloudflare record {name}: {error:#}");
                    active.problem = Some("Cloudflare DNS sync failed.".into());
                }
            }
        }
        if let Some(gateway) = gateway {
            sync_gateway_dns(db, &token, &profile, gateway, &regional_addresses, &mut active)?;
        }
        Ok(active)
    }
}

pub(crate) fn selected_zone() -> Result<Option<String>> {
    Ok(crate::storage::connect()?
        .query_one("SELECT zone_name FROM vmotter.cloudflare_dns WHERE id", &[])?
        .get(0))
}

fn lock_sync() -> Result<Option<postgres::Client>> {
    let mut db = crate::storage::connect()?;
    let locked: bool = db
        .query_one("SELECT pg_try_advisory_lock(197011, 28)", &[])?
        .get(0);
    Ok(locked.then_some(db))
}

fn load_status(db: &mut postgres::Client) -> Result<SyncStatus> {
    status_from_value(
        db.query_one(
            "SELECT sync_status FROM vmotter.cloudflare_dns WHERE id",
            &[],
        )?
        .get(0),
    )
}

fn status_from_value(value: Option<serde_json::Value>) -> Result<SyncStatus> {
    value
        .map(serde_json::from_value)
        .transpose()
        .map(Option::unwrap_or_default)
        .context("read the shared Cloudflare sync status")
}

fn profile(db: &mut postgres::Client) -> Result<Option<Profile>> {
    let row = db.query_one(
        "SELECT owner, zone_id, zone_name, token FROM vmotter.cloudflare_dns WHERE id",
        &[],
    )?;
    Ok(row.get::<_, Option<String>>(1).map(|id| Profile {
        owner: row.get(0),
        zone: Zone {
            id,
            name: row.get(2),
        },
        encrypted_token: row.get(3),
    }))
}

fn marker(owner: Uuid) -> String {
    format!("VMOtter managed DNS {owner}")
}

fn gateway_marker(owner: Uuid) -> String {
    format!("VMOtter managed Gateway DNS {owner}")
}

fn sync_gateway_dns(
    db: &mut postgres::Client,
    token: &str,
    profile: &Profile,
    gateway: GatewayDns<'_>,
    regional_addresses: &BTreeMap<String, IpAddr>,
    active: &mut SyncStatus,
) -> Result<()> {
    let (generation, _) = edge::policy()?;
    let direct = matches!(gateway, GatewayDns::Region(_));
    let Some(hosts) = gateway_publication::confirmed(db, generation, direct)? else {
        active.problem = Some(if direct {
            "Waiting for Edge to confirm direct Gateway HTTPS."
        } else {
            "Waiting for a current Gateway policy confirmation from Edge."
        }.into());
        return Ok(());
    };
    let marker = gateway_marker(profile.owner);
    let target = match gateway {
        GatewayDns::Tunnel(tunnel) => Some(GatewayTarget::Tunnel(tunnel)),
        GatewayDns::Region(region) => regional_addresses.get(region).and_then(|address| {
            match address {
                IpAddr::V4(address) if edge::public_address(*address) => Some(GatewayTarget::Direct(*address)),
                _ => None,
            }
        }),
    };
    let records = records_with_marker(token, &profile.zone, &marker)?;
    let Some(target) = target else {
        active.problem = Some("Configure a public IPv4 address for the Gateway DNS region.".into());
        for record in records.iter().filter(|record| record.kind == "A") {
            delete(token, &profile.zone, record)?;
        }
        return Ok(());
    };
    let (desired, rejected) = gateway_dns_records(&profile.zone.name, target, hosts);
    if rejected {
        active.problem = Some(if direct {
            "Gateway hostnames must belong to the selected DNS zone."
        } else {
            "Gateway hostnames need first-level names in the selected TLS zone."
        }.into());
    }
    for record in &records {
        if !desired.contains_key(&record.name) {
            delete(token, &profile.zone, record)?;
        }
    }
    for (name, wanted) in desired {
        match ensure_record_with_marker(token, profile, &name, &wanted, &marker) {
            Ok(true) => { active.linked.insert(name); }
            Ok(false) => active.problem = Some("A DNS name is already in use.".into()),
            Err(error) => {
                eprintln!("VMOtter could not sync Gateway DNS record {name}: {error:#}");
                active.problem = Some("Cloudflare Gateway DNS sync failed.".into());
            }
        }
    }
    Ok(())
}

fn gateway_dns_records(
    zone: &str,
    target: GatewayTarget,
    hosts: BTreeSet<String>,
) -> (BTreeMap<String, DesiredRecord>, bool) {
    let suffix = format!(".{zone}");
    let mut rejected = false;
    let records = hosts
        .into_iter()
        .filter_map(|host| {
            if !host.strip_suffix(&suffix).is_some_and(|label| {
                vmotter_edge::valid_hostname(label)
                    && (matches!(target, GatewayTarget::Direct(_)) || !label.contains('.'))
            }) {
                rejected = true;
                return None;
            }
            let desired = match target {
                GatewayTarget::Tunnel(tunnel) => DesiredRecord {
                    kind: "CNAME",
                    content: format!("{tunnel}.cfargotunnel.com"),
                    proxied: true,
                },
                GatewayTarget::Direct(address) => DesiredRecord {
                    kind: "A",
                    content: address.to_string(),
                    proxied: false,
                },
            };
            Some((host, desired))
        })
        .collect();
    (records, rejected)
}

fn zones(token: &str) -> Result<Vec<Zone>> {
    let mut zones = list::<Zone>(token, "/zones", &[("status", "active")])?;
    zones.retain(|zone| {
        valid_id(&zone.id)
            && zone.name.len() <= 182
            && zone.name.contains('.')
            && vmotter_edge::valid_hostname(&zone.name)
    });
    zones.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(zones)
}

fn records(token: &str, zone: &Zone, filters: &[(&str, &str)]) -> Result<Vec<Record>> {
    ensure!(valid_id(&zone.id), "invalid Cloudflare zone ID");
    list(token, &format!("/zones/{}/dns_records", zone.id), filters)
}

fn managed_records(token: &str, zone: &Zone, owner: Uuid) -> Result<Vec<Record>> {
    records_with_marker(token, zone, &marker(owner))
}

fn records_with_marker(token: &str, zone: &Zone, marker: &str) -> Result<Vec<Record>> {
    let mut records = records(token, zone, &[("comment.exact", marker)])?;
    records.retain(|record| {
        matches!(record.kind.as_str(), "A" | "AAAA" | "CNAME")
            && record.comment.as_deref() == Some(marker)
    });
    Ok(records)
}

fn ensure_record(
    token: &str,
    profile: &Profile,
    name: &str,
    desired: &DesiredRecord,
) -> Result<bool> {
    ensure_record_with_marker(token, profile, name, desired, &marker(profile.owner))
}

fn ensure_record_with_marker(
    token: &str,
    profile: &Profile,
    name: &str,
    desired: &DesiredRecord,
    marker: &str,
) -> Result<bool> {
    let at_name = records(token, &profile.zone, &[("name.exact", name)])?;
    let mut ours = None;
    for record in &at_name {
        if matches!(record.kind.as_str(), "A" | "AAAA" | "CNAME")
            && record.comment.as_deref() == Some(marker)
            && ours.is_none()
        {
            ours = Some(record);
        } else {
            return Ok(false);
        }
    }
    if ours.is_some_and(|record| {
        record.kind == desired.kind
            && record.content == desired.content
            && record.proxied == Some(desired.proxied)
    }) {
        return Ok(true);
    }
    let mut path = format!("/zones/{}/dns_records", profile.zone.id);
    let method = if let Some(record) = ours {
        ensure!(valid_id(&record.id), "invalid Cloudflare record ID");
        path.push('/');
        path.push_str(&record.id);
        "PATCH"
    } else {
        "POST"
    };
    request::<serde_json::Value>(
        token,
        method,
        &path,
        &[],
        Some(serde_json::json!({
            "name": name, "type": desired.kind, "content": desired.content, "proxied": desired.proxied,
            "ttl": if desired.proxied { 1 } else { 300 }, "comment": marker,
        })),
    )?;
    Ok(true)
}

fn delete(token: &str, zone: &Zone, record: &Record) -> Result<()> {
    ensure!(
        valid_id(&zone.id) && valid_id(&record.id),
        "invalid Cloudflare DNS resource ID"
    );
    request::<serde_json::Value>(
        token,
        "DELETE",
        &format!("/zones/{}/dns_records/{}", zone.id, record.id),
        &[],
        None,
    )?;
    Ok(())
}

fn valid_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn list<T: DeserializeOwned>(token: &str, path: &str, filters: &[(&str, &str)]) -> Result<Vec<T>> {
    let mut output = Vec::new();
    for page in 1..=100 {
        let page_str = page.to_string();
        let mut query = filters.to_vec();
        query.extend([("per_page", "50"), ("page", page_str.as_str())]);
        let response = request::<Vec<T>>(token, "GET", path, &query, None)?;
        let total = response
            .result_info
            .and_then(|info| info.total_pages)
            .unwrap_or(1);
        output.extend(response.result.context("Cloudflare returned no result")?);
        if page >= total {
            return Ok(output);
        }
    }
    bail!("Cloudflare DNS changes are paused because the API result exceeded the page limit")
}

fn request<T: DeserializeOwned>(
    token: &str,
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    data: Option<serde_json::Value>,
) -> Result<Envelope<T>> {
    ensure!(
        (20..=256).contains(&token.len())
            && token
                .bytes()
                .all(|byte| { byte.is_ascii_alphanumeric() || b"-_".contains(&byte) }),
        "invalid Cloudflare API token"
    );
    let mut command = Command::new("curl");
    command
        .args([
            "-q",
            "--config",
            "-",
            "--silent",
            "--show-error",
            "--connect-timeout",
            "4",
            "--max-time",
            "12",
            "--request",
            method,
            "--url",
        ])
        .arg(format!("{BASE}{path}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if !query.is_empty() {
        command.arg("--get");
        for (key, value) in query {
            command.args(["--data-urlencode", &format!("{key}={value}")]);
        }
    }
    if let Some(data) = data {
        command.args([
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            &data.to_string(),
        ]);
    }
    let mut child = command.spawn().context("start the Cloudflare API client")?;
    let mut stdin = child
        .stdin
        .take()
        .context("open the Cloudflare client input")?;
    writeln!(stdin, "header = \"Authorization: Bearer {token}\"")?;
    drop(stdin);
    let output = child
        .wait_with_output()
        .context("wait for Cloudflare API")?;
    ensure!(output.status.success(), "Cloudflare API connection failed");
    let response: Envelope<T> = serde_json::from_slice(&output.stdout)
        .map_err(|_| anyhow!("Cloudflare returned an invalid response"))?;
    ensure!(response.success, "Cloudflare refused the DNS operation");
    Ok(response)
}

#[cfg(test)]
mod gateway_tests {
    use super::*;

    #[test]
    fn publishes_only_first_level_names_in_the_selected_zone() {
        let id = Uuid::new_v4();
        let hosts = [
            "web.example.net",
            "web.apps.example.net",
            "example.net",
            "web.other.net",
        ]
        .map(str::to_owned)
        .into_iter()
        .collect();
        let (records, rejected) = gateway_dns_records("example.net", GatewayTarget::Tunnel(id), hosts);
        assert!(rejected);
        assert_eq!(records.len(), 1);
        let record = &records["web.example.net"];
        assert_eq!(record.kind, "CNAME");
        assert_eq!(record.content, format!("{id}.cfargotunnel.com"));
        assert!(record.proxied);
        assert_ne!(marker(id), gateway_marker(id));
    }

    #[test]
    fn direct_https_publishes_exact_nested_dns_only_a_records() {
        let address = "203.0.113.4".parse().unwrap();
        let hosts = ["web.seoul.public.example.net", "*.example.net", "example.net", "example.net.other"]
            .map(str::to_owned).into_iter().collect();
        let (records, rejected) = gateway_dns_records("example.net", GatewayTarget::Direct(address), hosts);
        assert!(rejected);
        assert_eq!(records.len(), 1);
        let record = &records["web.seoul.public.example.net"];
        assert_eq!(record.kind, "A");
        assert_eq!(record.content, "203.0.113.4");
        assert!(!record.proxied);
    }

}
