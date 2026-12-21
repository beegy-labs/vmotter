use anyhow::{Context, Result, ensure};
use std::{
    io::{self, Read},
    path::Path,
    time::Duration,
};
use uuid::Uuid;

pub(crate) fn metrics(
    origin: &str,
    job: Uuid,
    hours: Option<u8>,
    ca_certificate: Option<&Path>,
) -> Result<serde_json::Value> {
    let origin = origin.trim_end_matches('/');
    let uri: ureq::http::Uri = origin.parse().context("enter the HTTPS Monitor origin")?;
    ensure!(
        uri.scheme_str() == Some("https")
            && uri.path_and_query().is_none_or(|path| path.as_str() == "/")
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@')),
        "enter only the HTTPS Monitor origin"
    );
    let path = if let Some(hours) = hours {
        ensure!(
            (1..=24).contains(&hours),
            "history range must be between 1 and 24 hours"
        );
        format!("history?hours={hours}")
    } else {
        "metrics".into()
    };
    let mut token = String::new();
    io::stdin()
        .lock()
        .take(4098)
        .read_to_string(&mut token)
        .context("read the Monitor access token from standard input")?;
    let token = token.trim_end_matches(['\n', '\r']);
    ensure!(
        !token.is_empty()
            && token.len() <= 4096
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
        "invalid Monitor access token"
    );
    #[allow(
        deprecated,
        reason = "the CLI's standalone ssh-client build enables the ring provider"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let mut tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(provider));
    if let Some(path) = ca_certificate {
        let pem = std::fs::read(path).context("read Monitor CA certificate")?;
        let ca = ureq::tls::Certificate::from_pem(&pem).context("parse Monitor CA certificate")?;
        tls = tls.root_certs(ureq::tls::RootCerts::new_with_certs(&[ca]));
    }
    let agent = ureq::Agent::config_builder()
        .tls_config(tls.build())
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(true)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .new_agent();
    let mut response = agent
        .get(format!("{origin}/monitor/v1/instances/{job}/{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Cache-Control", "no-store")
        .call()
        .context("query Monitor")?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .context("read Monitor response")?;
    serde_json::from_slice(&bytes).context("decode Monitor response")
}

pub(crate) fn compare(
    legacy: &std::path::Path,
    monitor: &std::path::Path,
    from: u64,
    to: u64,
    tolerance_percent: f64,
) -> Result<()> {
    use vmotter_observation::{
        Counter, Counters, Sample,
        history::{Window, bucket},
    };
    ensure!(
        (0.0..=100.0).contains(&tolerance_percent),
        "tolerance must be between 0 and 100 percent"
    );
    #[derive(serde::Deserialize)]
    struct MonitorHistory {
        step_ms: u64,
        points: Vec<serde_json::Value>,
    }
    let legacy: Vec<vmotter_worker::InstanceMetrics> = read_fixture(legacy)?;
    let monitor: MonitorHistory = read_fixture(monitor)?;
    let window =
        Window::new(from, to, monitor.step_ms, 5000).context("invalid comparison window")?;
    let mut samples: Vec<_> = legacy
        .into_iter()
        .filter_map(|row| {
            Some((
                1,
                Sample {
                    event_id: Uuid::nil(),
                    sampled_at_ms: row.sampled_at_ms?,
                    counters: Counters {
                        cpu_time_ns: row.cpu_time_ns.map(Counter),
                        vcpus: row.vcpus,
                        network_rx_bytes: row.network_rx_bytes.map(Counter),
                        network_tx_bytes: row.network_tx_bytes.map(Counter),
                        disk_read_bytes: row.disk_read_bytes.map(Counter),
                        disk_write_bytes: row.disk_write_bytes.map(Counter),
                        disk_read_requests: row.disk_read_requests.map(Counter),
                        disk_write_requests: row.disk_write_requests.map(Counter),
                        ..Default::default()
                    },
                },
            ))
        })
        .collect();
    samples.sort_unstable_by_key(|(_, row)| row.sampled_at_ms);
    ensure!(
        !samples
            .windows(2)
            .any(|rows| rows[0].1.sampled_at_ms == rows[1].1.sampled_at_ms),
        "ambiguous duplicate legacy timestamps"
    );
    let legacy = bucket(window, &samples);
    ensure!(
        legacy.len() == monitor.points.len(),
        "Monitor bucket count does not match the comparison window"
    );
    let fields = [
        "cpu_percent",
        "network_rx_bytes_per_s",
        "network_tx_bytes_per_s",
        "disk_read_bytes_per_s",
        "disk_write_bytes_per_s",
        "disk_read_iops",
        "disk_write_iops",
    ];
    let mut compared = 0;
    let mut gaps = 0;
    let mut differences = 0;
    let mut examples = Vec::new();
    for (before, after) in legacy.into_iter().zip(monitor.points) {
        ensure!(
            after["time_ms"].as_u64() == Some(before.time_ms),
            "Monitor bucket timestamps do not match"
        );
        let before = serde_json::to_value(before)?;
        for field in fields {
            let left = before[field].as_f64();
            let right = after[field].as_f64();
            match (left, right) {
                (Some(left), Some(right)) => {
                    compared += 1;
                    let absolute = (left - right).abs();
                    let limit =
                        (left.abs().max(right.abs()) * tolerance_percent / 100.0).max(0.000001);
                    if absolute > limit {
                        differences += 1;
                        if examples.len() < 20 {
                            examples.push(serde_json::json!({
                                "time_ms":before["time_ms"],"metric":field,"legacy":left,"monitor":right,
                            }));
                        }
                    }
                }
                (None, None) => {}
                _ => gaps += 1,
            }
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "paired_values": compared, "unpaired_values": gaps, "differences": differences,
            "tolerance_percent": tolerance_percent, "examples": examples,
        }))?
    );
    ensure!(
        compared > 0 && gaps == 0 && differences == 0,
        "comparison requires review"
    );
    Ok(())
}

fn read_fixture<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<T> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "comparison input exceeds 32 MiB"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
