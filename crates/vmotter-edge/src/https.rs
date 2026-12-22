use super::{Config, Policy, TlsListener};
use anyhow::{Context, Result, anyhow};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use std::{fs, hash::DefaultHasher, hash::Hasher};
use webpki::EndEntityCert;

fn certificate_revision<'a>(
    listener: &TlsListener,
    service: &str,
    hosts: impl Iterator<Item = &'a str>,
) -> Result<u64> {
    let certificate = fs::read(&listener.certificate)
        .with_context(|| format!("read the Edge {service} certificate chain"))?;
    let leaf = CertificateDer::from_pem_slice(&certificate)
        .map_err(|error| anyhow!("read the Edge {service} leaf certificate: {error}"))?;
    let parsed = EndEntityCert::try_from(&leaf)
        .with_context(|| format!("parse the Edge {service} leaf certificate"))?;
    for name in hosts {
        let identity = ServerName::try_from(name).with_context(|| format!("invalid {service} hostname"))?;
        parsed
            .verify_is_valid_for_subject_name(&identity)
            .with_context(|| format!("the Edge {service} certificate does not cover {name}"))?;
    }

    // A refreshed certificate chain must reload Nginx even if routes are unchanged.
    let mut revision = DefaultHasher::new();
    revision.write(&certificate);
    Ok(revision.finish())
}

pub(super) fn render(config: &Config, policy: &Policy) -> Result<String> {
    let mut revision = String::new();
    if let Some(listener) = &config.https {
        let hash = certificate_revision(listener, "HTTPS", policy.public_http_hosts())?;
        revision.push_str(&format!("# HTTPS certificate revision {hash:016x}\n"));
    }
    if let Some(listener) = &config.ssh_tls {
        let hosts = policy.ssh_tls.iter().map(|route| route.hostname.as_str());
        let hash = certificate_revision(listener, "SSH over TLS", hosts)?;
        revision.push_str(&format!("# SSH over TLS certificate revision {hash:016x}\n"));
    }
    revision.push_str(&policy.nginx(config));
    Ok(revision)
}
