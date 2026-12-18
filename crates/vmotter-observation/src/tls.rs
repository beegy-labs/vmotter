use anyhow::{Context, Result, ensure};
use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use ring::digest::{SHA256, digest};
use rustls::{
    RootCertStore, ServerConfig, crypto::aws_lc_rs::default_provider, server::WebPkiClientVerifier,
};
use serde::Deserialize;
use std::{fs::File, io::BufReader, path::PathBuf, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};
pub use tokio_rustls::TlsAcceptor as Acceptor;

#[derive(Clone)]
pub struct VerifiedCertificate(pub [u8; 32]);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsSettings {
    ca_certificate: PathBuf,
    certificate: PathBuf,
    private_key: PathBuf,
}

pub fn acceptor(settings: TlsSettings) -> Result<Acceptor> {
    build_acceptor(settings, false)
}

pub fn enrollment_acceptor(settings: TlsSettings) -> Result<Acceptor> {
    build_acceptor(settings, true)
}

fn build_acceptor(settings: TlsSettings, allow_enrollment: bool) -> Result<Acceptor> {
    let provider = Arc::new(default_provider());
    let mut ca = BufReader::new(File::open(settings.ca_certificate).context("open management CA")?);
    let mut roots = RootCertStore::empty();
    for certificate in rustls_pemfile::certs(&mut ca) {
        roots.add(certificate?)?;
    }
    ensure!(!roots.is_empty(), "management CA is empty");
    let mut cert =
        BufReader::new(File::open(settings.certificate).context("open management certificate")?);
    let chain = rustls_pemfile::certs(&mut cert).collect::<std::io::Result<Vec<_>>>()?;
    let mut key = BufReader::new(File::open(settings.private_key).context("open management key")?);
    let key = rustls_pemfile::private_key(&mut key)?.context("missing management key")?;
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone());
    let verifier = if allow_enrollment {
        verifier.allow_unauthenticated().build()?
    } else {
        verifier.build()?
    };
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)?;
    Ok(Acceptor::from(Arc::new(config)))
}

pub async fn serve(listener: TcpListener, router: Router, tls: Acceptor) -> std::io::Result<()> {
    let connections = Arc::new(Semaphore::new(128));
    loop {
        let (stream, _) = listener.accept().await?;
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let tls = tls.clone();
        let router = router.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(4), tls.accept(stream)).await
            else {
                return;
            };
            let certificate = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first());
            let router = if let Some(certificate) = certificate {
                let fingerprint = certificate_fingerprint(certificate.as_ref());
                router.layer(Extension(VerifiedCertificate(fingerprint)))
            } else {
                router
            };
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(5))
                .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
                .await;
        });
    }
}

pub fn certificate_fingerprint(der: &[u8]) -> [u8; 32] {
    digest(&SHA256, der)
        .as_ref()
        .try_into()
        .expect("SHA-256 produces 32 bytes")
}
