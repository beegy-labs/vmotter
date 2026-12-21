use crate::identity::auth;
use super::{ApiError, App, observation_policy::Master};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use ring::{
    digest::{Digest, SHA256, digest},
    rand::{SystemRandom, generate},
};
use serde::Deserialize;
use std::{fs, path::PathBuf, process::Command, sync::Arc};
use tokio::{sync::Semaphore, task};
use uuid::Uuid;
use vmotter_observation::tls::{self, VerifiedCertificate};

const REGISTRATION_LIFETIME_MS: u64 = 600_000;
const CERTIFICATE_LIFETIME_MS: u64 = 23 * 3_600_000;
const MAX_CSR: usize = 12 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Issuer {
    ca_certificate: PathBuf,
    ca_private_key: PathBuf,
    trust_chain: PathBuf,
}

pub(super) struct Authority {
    issuer: Issuer,
    chain: String,
    slots: Arc<Semaphore>,
}

impl Authority {
    pub(super) fn new(issuer: Issuer) -> Result<Self> {
        ensure!(
            issuer.ca_certificate.is_absolute() && issuer.ca_private_key.is_absolute(),
            "certificate authority requires absolute file paths"
        );
        ensure!(
            issuer.ca_certificate.is_file() && issuer.ca_private_key.is_file(),
            "certificate authority files are unavailable"
        );
        let chain = fs::read_to_string(&issuer.trust_chain)
            .context("read certificate authority trust chain")?;
        ensure!(
            !chain.is_empty() && chain.len() <= 64 * 1024,
            "invalid certificate authority chain"
        );
        Ok(Self {
            issuer,
            chain,
            slots: Arc::new(Semaphore::new(2)),
        })
    }

    fn sign(&self, csr: &str, registration: Uuid) -> Result<(String, [u8; 32])> {
        let temp = tempfile::tempdir()?;
        let request = temp.path().join("request.pem");
        let extensions = temp.path().join("client.ext");
        fs::write(&request, csr)?;
        fs::write(
            &extensions,
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
        )?;
        let certificate = Command::new("openssl")
            .arg("x509")
            .arg("-req")
            .arg("-in")
            .arg(&request)
            .arg("-CA")
            .arg(&self.issuer.ca_certificate)
            .arg("-CAkey")
            .arg(&self.issuer.ca_private_key)
            .arg("-passin")
            .arg("pass:")
            .arg("-set_serial")
            .arg(format!("0x{}", Uuid::new_v4().simple()))
            .arg("-days")
            .arg("1")
            .arg("-subj")
            .arg(format!("/CN={registration}"))
            .arg("-extfile")
            .arg(&extensions)
            .output()?;
        ensure!(
            certificate.status.success() && certificate.stdout.len() <= 16 * 1024,
            "certificate request signature or key rejected"
        );
        let pem = String::from_utf8(certificate.stdout)?;
        let mut bytes = pem.as_bytes();
        let der = rustls_pemfile::certs(&mut bytes)
            .next()
            .transpose()?
            .context("missing signed certificate")?;
        Ok((pem, tls::certificate_fingerprint(der.as_ref())))
    }
}

fn unavailable() -> ApiError {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Observation certificate service unavailable.",
    )
}

fn now() -> u64 {
    super::observation_policy::epoch_ms()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    host_id: Uuid,
    role: String,
    #[serde(default)]
    host_collector: bool,
}

pub(super) async fn register(
    State(app): State<App>,
    principal: Option<axum::Extension<auth::Principal>>,
    Json(input): Json<Registration>,
) -> Result<impl IntoResponse, ApiError> {
    let master = app
        .observation_master
        .as_ref()
        .filter(|master| master.authority.is_some())
        .ok_or((StatusCode::NOT_FOUND, "Observation enrollment is disabled."))?;
    if !matches!(input.role.as_str(), "node" | "monitor" | "master" | "edge")
        || (input.host_collector && input.role != "node")
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid observation role."));
    }
    if input.role == "node" && master.statically_configured(input.host_id) {
        return Err((
            StatusCode::CONFLICT,
            "Remove the static Node registration before automatic enrollment.",
        ));
    }
    let id = Uuid::new_v4();
    let secret = generate::<[u8; 32]>(&SystemRandom::new()).map_err(|_| unavailable())?;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let token = URL_SAFE_NO_PAD.encode(secret.expose());
    let token_hash = digest(&SHA256, token.as_bytes());
    let expiry = (now() + REGISTRATION_LIFETIME_MS) as i64;
    let created = task::spawn_blocking(move || -> Result<_> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        if tx.query_opt("SELECT 1 FROM vmotter.fleet_hosts WHERE id=$1 FOR UPDATE", &[&input.host_id])?.is_none() {
            return Ok(0);
        }
        tx.execute("UPDATE vmotter.observation_registration SET revoked=true
                    WHERE host_id=$1 AND role=$2 AND certificate IS NULL AND NOT revoked", &[&input.host_id, &input.role])?;
        let created = tx.execute(
            "INSERT INTO vmotter.observation_registration(id,host_id,role,token_hash,expires_at_ms,host_collector)
             VALUES($1,$2,$3,$4,$5,$6)",
            &[&id, &input.host_id, &input.role, &token_hash.as_ref(), &expiry, &input.host_collector])?;
        let actor = auth::audit_actor(&mut tx, principal.map(|axum::Extension(actor)| actor.0))?;
        let detail = serde_json::json!({"actor_id": actor, "host_id": input.host_id, "role": input.role});
        tx.query_one(
            "SELECT vmotter.append_observation_journal('audit',NULL,$1,'observation_registration_created',NULL,$2)",
            &[&id, &detail],
        )?;
        tx.commit()?;
        Ok(created)
    }).await.map_err(|_| unavailable())?.map_err(|_| unavailable())?;
    if created == 0 {
        return Err((StatusCode::NOT_FOUND, "Observation host unavailable."));
    }
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "registration_id": id, "registration_token": token, "expires_at_ms": expiry,
        })),
    ))
}

pub(super) async fn revoke(
    State(app): State<App>,
    principal: Option<axum::Extension<auth::Principal>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    if app
        .observation_master
        .as_ref()
        .and_then(|master| master.authority.as_ref())
        .is_none()
    {
        return Err((StatusCode::NOT_FOUND, "Observation enrollment is disabled."));
    }
    let updated = task::spawn_blocking(move || -> Result<_> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let Some(row) = tx.query_opt(
            "SELECT host_id,role,revoked FROM vmotter.observation_registration WHERE id=$1 FOR UPDATE",
            &[&id],
        )? else { return Ok(false); };
        if !row.get::<_, bool>(2) {
            tx.execute("UPDATE vmotter.observation_registration SET revoked=true WHERE id=$1", &[&id])?;
            let actor = auth::audit_actor(&mut tx, principal.map(|axum::Extension(actor)| actor.0))?;
            let detail = serde_json::json!({"actor_id": actor, "host_id": row.get::<_, Uuid>(0),
                "role": row.get::<_, &str>(1), "before": {"revoked": false}, "after": {"revoked": true}});
            tx.query_one(
                "SELECT vmotter.append_observation_journal('audit',NULL,$1,'observation_registration_revoked',NULL,$2)",
                &[&id, &detail],
            )?;
        }
        tx.commit()?;
        Ok(true)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    if !updated {
        return Err((
            StatusCode::NOT_FOUND,
            "Observation registration unavailable.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Enroll {
    registration_id: Uuid,
    registration_token: String,
    csr: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Renew {
    csr: String,
}

enum Proof {
    Registration(Uuid, Digest),
    Certificate([u8; 32]),
}

pub(super) async fn enroll(
    State(master): State<Arc<Master>>,
    Json(input): Json<Enroll>,
) -> Result<impl IntoResponse, ApiError> {
    if input.registration_token.len() != 43 {
        return Err((StatusCode::FORBIDDEN, "Observation registration denied."));
    }
    let proof = Proof::Registration(
        input.registration_id,
        digest(&SHA256, input.registration_token.as_bytes()),
    );
    issue(master, input.csr, proof).await
}

pub(super) async fn renew(
    State(master): State<Arc<Master>>,
    peer: Option<Extension<VerifiedCertificate>>,
    Json(input): Json<Renew>,
) -> Result<impl IntoResponse, ApiError> {
    let Extension(peer) = peer.ok_or((
        StatusCode::UNAUTHORIZED,
        "Observation certificate required.",
    ))?;
    issue(master, input.csr, Proof::Certificate(peer.0)).await
}

async fn issue(
    master: Arc<Master>,
    csr: String,
    proof: Proof,
) -> Result<impl IntoResponse, ApiError> {
    let authority = master
        .authority
        .as_ref()
        .ok_or((StatusCode::NOT_FOUND, "Observation enrollment is disabled."))?;
    if csr.len() > MAX_CSR || !csr.starts_with("-----BEGIN CERTIFICATE REQUEST-----") {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid observation certificate request.",
        ));
    }
    let permit = authority.slots.clone().try_acquire_owned().map_err(|_| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            "Observation certificate service busy.",
        )
    })?;
    let signed = task::spawn_blocking(move || {
        let _permit = permit;
        persist_certificate(&master, &csr, proof)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?
    .ok_or((StatusCode::FORBIDDEN, "Observation registration denied."))?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(signed)))
}

fn persist_certificate(
    master: &Master,
    csr: &str,
    proof: Proof,
) -> Result<Option<serde_json::Value>> {
    let authority = master
        .authority
        .as_ref()
        .context("missing enrollment authority")?;
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.batch_execute("SET LOCAL statement_timeout='3000ms'")?;
    let columns = "SELECT id,host_id,role,csr_hash,certificate,certificate_until_ms FROM vmotter.observation_registration";
    let now = now() as i64;
    let enrolled = matches!(&proof, Proof::Registration(..));
    let csr_hash = digest(&SHA256, csr.as_bytes());
    let row = match proof {
        Proof::Registration(id, token_hash) => tx.query_opt(
            &format!("{columns} WHERE id=$1 AND token_hash=$2 AND NOT revoked AND expires_at_ms>$3 FOR UPDATE"),
            &[&id, &token_hash.as_ref(), &now])?,
        Proof::Certificate(fingerprint) => tx.query_opt(
            &format!("{columns} WHERE NOT revoked AND certificate_until_ms>$2 AND (certificate_sha256=$1 OR
                     (previous_sha256=$1 AND previous_until_ms>$2 AND csr_hash=$3)) FOR UPDATE"),
            &[&&fingerprint[..], &now, &csr_hash.as_ref()])?,
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let id: Uuid = row.get(0);
    let host: Uuid = row.get(1);
    let role: &str = row.get(2);
    let previous: Option<&[u8]> = row.get(3);
    let (certificate, valid_until_ms) = if previous == Some(csr_hash.as_ref()) {
        (String::from_utf8(row.get(4))?, row.get::<_, i64>(5))
    } else {
        if enrolled && previous.is_some() {
            return Ok(None);
        }
        let (pem, fingerprint) = authority.sign(csr, id)?;
        let expiry = now + CERTIFICATE_LIFETIME_MS as i64;
        tx.execute("UPDATE vmotter.observation_registration SET revoked=true
                    WHERE host_id=$1 AND role=$2 AND id<>$3 AND NOT revoked AND certificate IS NOT NULL",
                   &[&host, &role, &id])?;
        tx.execute("UPDATE vmotter.observation_registration SET csr_hash=$2, certificate=$3,
                    previous_sha256=certificate_sha256, previous_until_ms=least(certificate_until_ms,$6),
                    certificate_sha256=$4, certificate_until_ms=$5 WHERE id=$1",
                   &[&id, &csr_hash.as_ref(), &pem.as_bytes(), &&fingerprint[..], &expiry, &(now + REGISTRATION_LIFETIME_MS as i64)])?;
        (pem, expiry)
    };
    tx.commit()?;
    let source = match role {
        "master" | "edge" => format!("{role}.{host}"),
        _ => host.to_string(),
    };
    Ok(Some(serde_json::json!({
        "registration_id": id, "source_id": source, "role": role, "certificate": certificate,
        "trust_chain": authority.chain, "valid_until_ms": valid_until_ms,
    })))
}
