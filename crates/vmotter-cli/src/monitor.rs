use anyhow::{Context, Result, ensure};
use std::{
    io::{self, Read},
    time::Duration,
};
use uuid::Uuid;

pub(crate) fn metrics(origin: &str, job: Uuid, hours: Option<u8>) -> Result<serde_json::Value> {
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
        let end: u64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
            .try_into()?;
        let from = end.saturating_sub(u64::from(hours) * 3_600_000);
        format!("history?from_ms={from}")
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
    let agent = ureq::Agent::config_builder()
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
