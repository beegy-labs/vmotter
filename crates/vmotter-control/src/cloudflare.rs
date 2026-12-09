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
    net::IpAddr,
    process::{Command, Stdio},
    sync::Mutex,
};
use uuid::Uuid;

const BASE: &str = "https://api.cloudflare.com/client/v4";

pub(crate) struct Integration {
    key: XChaCha20Poly1305,
    operation: Mutex<()>,
    status: Mutex<SyncStatus>,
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

#[derive(Clone, Default, Serialize)]
struct SyncStatus {
    linked: BTreeSet<String>,
    wildcards: Vec<String>,
    problem: Option<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct Settings {
    supported: bool,
    zone: Option<Zone>,
    linked: usize,
    wildcards: Vec<String>,
    regional_ingress: BTreeMap<String, IpAddr>,
    problem: Option<&'static str>,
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
        Ok(Some(Self {
            key,
            operation: Mutex::default(),
            status: Mutex::default(),
        }))
    }

    pub(crate) fn view(integration: Option<&Self>) -> Result<Settings> {
        let zone = profile()?.map(|profile| profile.zone);
        let status = integration
            .map(|integration| {
                integration
                    .status
                    .lock()
                    .expect("Cloudflare sync status")
                    .clone()
            })
            .unwrap_or_default();
        Ok(Settings {
            supported: integration.is_some(),
            zone,
            linked: status.linked.len(),
            wildcards: status.wildcards,
            regional_ingress: jobs::regional_ingress()?,
            problem: status.problem,
        })
    }

    pub(crate) fn linked(&self) -> BTreeSet<String> {
        self.status
            .lock()
            .expect("Cloudflare sync status")
            .linked
            .clone()
    }

    pub(crate) fn wildcards(&self) -> Vec<String> {
        self.status
            .lock()
            .expect("Cloudflare sync status")
            .wildcards
            .clone()
    }

    pub(crate) fn verify(&self, request: VerifyRequest) -> Result<Vec<Zone>> {
        let token = match request.token {
            Some(token) => token,
            None => self.decrypt(&profile()?.context("enter a Cloudflare API token")?)?,
        };
        zones(&token)
    }

    pub(crate) fn save(&self, request: SaveRequest) -> Result<()> {
        let _guard = self
            .operation
            .lock()
            .expect("Cloudflare reconciliation lock");
        let original = profile()?;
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

        let owner: Uuid = jobs::connect()?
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
            for record in managed_records(&token, &original.zone, original.owner)? {
                delete(&token, &original.zone, &record)?;
            }
        }

        jobs::connect()?.execute(
            "UPDATE vmotter.cloudflare_dns SET zone_id = $1, zone_name = $2, token = $3 WHERE id AND owner = $4",
            &[&zone.id, &zone.name, &encrypted, &owner],
        )?;
        *self.status.lock().expect("Cloudflare sync status") = SyncStatus::default();
        Ok(())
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

    pub(crate) fn sync(&self, dns_config: Option<&dns::DnsConfig>) -> Result<()> {
        let _guard = self
            .operation
            .lock()
            .expect("Cloudflare reconciliation lock");
        match self.reconcile(dns_config) {
            Ok(status) => {
                *self.status.lock().expect("Cloudflare sync status") = status;
                Ok(())
            }
            Err(error) => {
                *self.status.lock().expect("Cloudflare sync status") = SyncStatus {
                    problem: Some("Cloudflare DNS sync failed."),
                    ..SyncStatus::default()
                };
                Err(error)
            }
        }
    }

    fn reconcile(&self, dns_config: Option<&dns::DnsConfig>) -> Result<SyncStatus> {
        let Some(profile) = profile()? else {
            return Ok(SyncStatus::default());
        };
        let token = self.decrypt(&profile)?;
        let routes = edge::public_ssh_routes()?;
        let mut wanted = BTreeMap::new();
        for (region, address) in jobs::regional_ingress()? {
            let kind = if address.is_ipv4() { "A" } else { "AAAA" };
            wanted.insert(
                dns::public_name("*", Some(&region), &profile.zone.name),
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
            active.problem = Some("Waiting for the edge to apply SSH routing.");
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
                    active.problem = Some("A DNS name is already in use.");
                }
                Err(error) => {
                    eprintln!("VMOtter could not sync Cloudflare record {name}: {error:#}");
                    active.problem = Some("Cloudflare DNS sync failed.");
                }
            }
        }
        Ok(active)
    }
}

pub(crate) fn selected_zone() -> Result<Option<String>> {
    Ok(jobs::connect()?
        .query_one("SELECT zone_name FROM vmotter.cloudflare_dns WHERE id", &[])?
        .get(0))
}

fn profile() -> Result<Option<Profile>> {
    let row = jobs::connect()?.query_one(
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
    let marker = marker(owner);
    let mut records = records(token, zone, &[("comment.exact", &marker)])?;
    records.retain(|record| {
        matches!(record.kind.as_str(), "A" | "AAAA" | "CNAME")
            && record.comment.as_deref() == Some(&marker)
    });
    Ok(records)
}

fn ensure_record(
    token: &str,
    profile: &Profile,
    name: &str,
    desired: &DesiredRecord,
) -> Result<bool> {
    let marker = marker(profile.owner);
    let at_name = records(token, &profile.zone, &[("name.exact", name)])?;
    let mut ours = None;
    for record in &at_name {
        if record.kind == desired.kind
            && record.comment.as_deref() == Some(&marker)
            && ours.is_none()
        {
            ours = Some(record);
        } else {
            return Ok(false);
        }
    }
    if ours.is_some_and(|record| {
        record.content == desired.content && record.proxied == Some(desired.proxied)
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
