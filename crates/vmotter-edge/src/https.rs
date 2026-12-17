use super::{Config, Policy};
use anyhow::{Context, Result, anyhow};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use std::{fs, hash::DefaultHasher, hash::Hasher};
use webpki::EndEntityCert;

pub(super) fn render(config: &Config, policy: &Policy) -> Result<String> {
    let Some(tls) = &config.https else {
        return Ok(policy.nginx(config));
    };
    let certificate =
        fs::read(&tls.certificate).context("read the Edge HTTPS certificate chain")?;
    let leaf = CertificateDer::from_pem_slice(&certificate)
        .map_err(|error| anyhow!("read the Edge HTTPS leaf certificate: {error}"))?;
    let parsed = EndEntityCert::try_from(&leaf).context("parse the Edge HTTPS leaf certificate")?;
    for name in policy.public_http_hosts() {
        let identity = ServerName::try_from(name).context("invalid HTTPS hostname")?;
        parsed
            .verify_is_valid_for_subject_name(&identity)
            .with_context(|| format!("the Edge HTTPS certificate does not cover {name}"))?;
    }

    // A refreshed certificate chain must reload Nginx even if routes are unchanged.
    let mut revision = DefaultHasher::new();
    revision.write(&certificate);
    Ok(format!(
        "# HTTPS certificate revision {:016x}\n{}",
        revision.finish(),
        policy.nginx(config)
    ))
}
