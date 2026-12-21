//! Management HTTPS clients reload client identities after atomic renewal.

use anyhow::{Context, Result, ensure};
use reqwest::{Certificate, Client, Identity};
use ring::digest::{SHA256, digest};
use std::{fs, path::PathBuf, sync::Mutex, time::Duration};

pub struct ManagementClient {
    identity: PathBuf,
    ca: Vec<Certificate>,
    active: Mutex<(ring::digest::Digest, Client)>,
}

impl ManagementClient {
    pub fn new(ca: PathBuf, identity: PathBuf) -> Result<Self> {
        let ca = Certificate::from_pem_bundle(&fs::read(ca).context("read management CA")?)?;
        ensure!(!ca.is_empty(), "management CA is empty");
        let pem = fs::read(&identity).context("read management identity")?;
        let active = Mutex::new((digest(&SHA256, &pem), Self::build(&ca, &pem)?));
        Ok(Self {
            ca,
            identity,
            active,
        })
    }

    fn build(ca: &[Certificate], pem: &[u8]) -> Result<Client> {
        Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .identity(Identity::from_pem(pem).context("invalid management identity")?)
            .tls_certs_only(ca.iter().cloned())
            .timeout(Duration::from_secs(4))
            .build()
            .context("build management client")
    }

    pub fn current(&self) -> Result<Client> {
        let mut active = self.active.lock().expect("management identity state");
        let pem = fs::read(&self.identity).context("read management identity")?;
        let fingerprint = digest(&SHA256, &pem);
        if fingerprint.as_ref() != active.0.as_ref() {
            *active = (fingerprint, Self::build(&self.ca, &pem)?);
        }
        Ok(active.1.clone())
    }
}
