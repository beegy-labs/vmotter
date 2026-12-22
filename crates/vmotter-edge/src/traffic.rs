use crate::{Config, Policy, invoke};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub(crate) const JOURNAL_TAG: &str = "vmotter_edge_traffic";
const WINDOW_SECONDS: u32 = 60;
const MAX_RECORDS: usize = 8192;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Traffic {
    pub window_seconds: u32,
    pub truncated: bool,
    pub endpoints: BTreeMap<String, Counters>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Counters {
    pub requests: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
    pub errors_5xx: u64,
}

pub(crate) fn collect(config: &Config, policy: &Policy) -> Result<Traffic> {
    let mut endpoints = BTreeMap::new();
    for pool in &policy.load_balancers {
        if pool.public {
            endpoints.insert(pool.hostname.clone(), Counters::default());
        }
        if config.private_listener.is_some()
            && let Some(host) = &pool.private_hostname
        {
            endpoints.insert(host.clone(), Counters::default());
        }
    }
    let output = invoke(
        Command::new("/usr/bin/journalctl").args([
            "--quiet",
            "--no-pager",
            "--since",
            &format!("-{WINDOW_SECONDS}s"),
            "--lines",
            &(MAX_RECORDS + 1).to_string(),
            "--output=cat",
            "--identifier",
            JOURNAL_TAG,
        ]),
        None,
    )
    .context("read load balancer traffic")?;
    let records = String::from_utf8_lossy(&output);
    let truncated = records.lines().count() > MAX_RECORDS;
    count(&mut endpoints, records.lines().rev().take(MAX_RECORDS));
    Ok(Traffic {
        window_seconds: WINDOW_SECONDS,
        truncated,
        endpoints,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficWindow {
    pub start: u64,
    pub truncated: bool,
    pub endpoints: Vec<EndpointWindow>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointWindow {
    pub id: Uuid,
    pub hostname: String,
    pub counters: Counters,
}

pub(crate) fn collect_window(config: &Config, policy: &Policy) -> Result<TrafficWindow> {
    // Leave a few seconds for journal ingestion before reading the previous minute.
    let end = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .saturating_sub(5)
        / u64::from(WINDOW_SECONDS)
        * u64::from(WINDOW_SECONDS);
    let start = end.saturating_sub(u64::from(WINDOW_SECONDS));
    let output = invoke(
        Command::new("/usr/bin/journalctl").args([
            "--quiet",
            "--no-pager",
            "--since",
            &format!("@{start}"),
            "--until",
            &format!("@{}.999999", end.saturating_sub(1)),
            "--lines",
            &(MAX_RECORDS + 1).to_string(),
            "--output=cat",
            "--identifier",
            JOURNAL_TAG,
        ]),
        None,
    )
    .context("read completed load balancer minute")?;
    let output = String::from_utf8_lossy(&output);
    let endpoints = count_window(config, policy, output.lines().rev().take(MAX_RECORDS));
    Ok(TrafficWindow {
        start,
        truncated: output.lines().count() > MAX_RECORDS,
        endpoints,
    })
}

fn count_window<'a>(
    config: &Config,
    policy: &Policy,
    records: impl Iterator<Item = &'a str>,
) -> Vec<EndpointWindow> {
    let mut endpoints = BTreeMap::new();
    for pool in &policy.load_balancers {
        let Some(id) = pool.resource_id else { continue };
        if pool.public {
            endpoints.insert((id, pool.hostname.as_str()), Counters::default());
        }
        if let Some(host) = pool
            .private_hostname
            .as_deref()
            .filter(|_| config.private_listener.is_some())
        {
            endpoints.insert((id, host), Counters::default());
        }
    }
    for record in records.filter_map(parse) {
        if let Some(counters) = record
            .id
            .and_then(|id| endpoints.get_mut(&(id, record.host)))
        {
            record.add_to(counters);
        }
    }
    // An unobserved endpoint may have just been installed. Report only observed traffic.
    endpoints
        .into_iter()
        .filter(|(_, counters)| counters.requests > 0)
        .map(|((id, hostname), counters)| EndpointWindow {
            id,
            hostname: hostname.to_owned(),
            counters,
        })
        .collect()
}

struct Record<'a> {
    host: &'a str,
    received: u64,
    sent: u64,
    status: u16,
    id: Option<Uuid>,
}

impl Record<'_> {
    fn add_to(&self, counters: &mut Counters) {
        counters.requests += 1;
        counters.received_bytes = counters.received_bytes.saturating_add(self.received);
        counters.sent_bytes = counters.sent_bytes.saturating_add(self.sent);
        counters.errors_5xx += u64::from((500..600).contains(&self.status));
    }
}

fn parse(line: &str) -> Option<Record<'_>> {
    let mut fields = line.split_ascii_whitespace();
    let record = Record {
        host: fields.next()?,
        received: fields.next()?.parse().ok()?,
        sent: fields.next()?.parse().ok()?,
        status: fields.next()?.parse().ok()?,
        id: fields.next().map(Uuid::parse_str).transpose().ok()?,
    };
    fields.next().is_none().then_some(record)
}

fn count<'a>(endpoints: &mut BTreeMap<String, Counters>, records: impl Iterator<Item = &'a str>) {
    for record in records.filter_map(parse) {
        if let Some(counters) = endpoints.get_mut(record.host) {
            record.add_to(counters);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Counters, count, parse};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    #[test]
    fn reads_old_and_new_access_log_formats() {
        let host = "lb-test.example.net";
        let id = Uuid::new_v4();
        let legacy = format!("{host} 10 20 200");
        let tagged = format!("{host} 10 20 503 {id}");
        assert_eq!(parse(&legacy).unwrap().id, None);
        let record = parse(&tagged).unwrap();
        assert_eq!(record.id, Some(id));
        let mut totals = Counters::default();
        record.add_to(&mut totals);
        assert_eq!(totals.errors_5xx, 1);
        assert!(parse(&format!("{tagged} extra")).is_none());
    }

    #[test]
    fn separates_public_and_private_requests_and_ignores_unmanaged_hosts() {
        let mut endpoints = BTreeMap::from([
            ("lb-web.example.net".into(), Counters::default()),
            ("lb-web.private.example.net".into(), Counters::default()),
        ]);
        count(
            &mut endpoints,
            [
                "lb-web.example.net 12 102 200",
                "lb-web.example.net 10 44 503",
                "lb-web.private.example.net 4 80 200",
                "unmanaged.example.net 10 20 200",
            ]
            .into_iter(),
        );
        let public = &endpoints["lb-web.example.net"];
        assert_eq!(
            (
                public.requests,
                public.received_bytes,
                public.sent_bytes,
                public.errors_5xx
            ),
            (2, 22, 146, 1)
        );
        assert_eq!(endpoints["lb-web.private.example.net"].requests, 1);
    }
}

// Client-facing IPv4 bytes, including protocol overhead. The NAT chains only
// see the first packet, so meter established traffic at the filter hooks.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct EdgeBytes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub seconds: f64,
    pub rx: u64,
    pub tx: u64,
}

fn uptime() -> Option<f64> {
    std::fs::read_to_string("/proc/uptime")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

pub(crate) fn meter_rules(config: &Config, policy: &Policy, start: f64) -> String {
    let mut rules = format!(
        "  counter edge_rx {{ }}\n  counter edge_tx {{ }}\n  chain meter_start {{ comment \"{start}\"; }}\n"
    );
    let listeners = std::iter::once(config.listen)
        .chain(config.https.iter().map(|v| v.listen))
        .chain(config.private_listener.iter().map(|v| v.listen))
        .chain(config.kubernetes.iter().map(|v| v.listen))
        .chain(config.ssh_version_listen)
        .chain(config.ssh_tls.iter().map(|v| v.listen));
    for (hook, side, direction) in [("input", "d", "rx"), ("output", "s", "tx")] {
        rules.push_str(&format!(
            "  chain measure_{hook} {{ type filter hook {hook} priority 10; policy accept;\n"
        ));
        for addr in listeners.clone() {
            let ip = if addr.ip().is_unspecified() {
                String::new()
            } else {
                format!("ip {side}addr {} ", addr.ip())
            };
            rules.push_str(&format!(
                "    {ip}tcp {side}port {} counter name edge_{direction} return\n",
                addr.port()
            ));
        }
        rules.push_str("  }\n");
    }
    rules.push_str(
        "  chain measure_forward { type filter hook forward priority 10; policy accept;\n",
    );
    for route in &policy.tcp {
        for (direction, counter, side) in [("original", "rx", "d"), ("reply", "tx", "s")] {
            rules.push_str(&format!("    ct direction {direction} ct status dnat ct original ip daddr {} ct original proto-dst {} ip {side}addr {} tcp {side}port {} counter name edge_{counter} return\n",route.public.ip(),route.public.port(),route.target.ip(),route.target.port()));
        }
    }
    rules.push_str("  }\n");
    rules
}

pub(crate) fn meter_start() -> Option<f64> {
    uptime()
}

pub(crate) fn read_meter() -> Option<EdgeBytes> {
    let output = invoke(
        Command::new("/usr/sbin/nft").args(["-j", "list", "table", "ip", "vmotter_edge"]),
        None,
    )
    .ok()?;
    let mut sample = parse_meter(&serde_json::from_slice(&output).ok()?, uptime()?)?;
    sample.host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| crate::valid_hostname(s));
    Some(sample)
}

fn parse_meter(report: &serde_json::Value, now: f64) -> Option<EdgeBytes> {
    let objects = report["nftables"].as_array()?;
    let start: f64 = objects
        .iter()
        .find(|obj| obj["chain"]["name"] == "meter_start")?["chain"]["comment"]
        .as_str()?
        .parse()
        .ok()?;
    let seconds = now - start;
    let bytes = |name: &str| {
        objects.iter().find(|obj| obj["counter"]["name"] == name)?["counter"]["bytes"].as_u64()
    };
    if !seconds.is_finite() || seconds < 1.0 {
        return None;
    }
    Some(EdgeBytes {
        host: None,
        seconds,
        rx: bytes("edge_rx")?,
        tx: bytes("edge_tx")?,
    })
}

#[test]
fn meter_needs_both_directions_and_a_valid_interval() {
    let mut data = serde_json::json!({"nftables":[{"chain":{"name":"meter_start","comment":"30.5"}},{"counter":{"name":"edge_rx","bytes":0}},{"counter":{"name":"edge_tx","bytes":1024}}]});
    assert!(parse_meter(&data, 29.).is_none());
    let result = parse_meter(&data, 45.5).unwrap();
    assert_eq!((result.seconds, result.rx, result.tx), (15., 0, 1024));
    data["nftables"].as_array_mut().unwrap().pop();
    assert!(parse_meter(&data, 45.5).is_none());
}
