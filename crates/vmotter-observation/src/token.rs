//! Short-lived Ed25519 tokens with explicit installation and project boundaries.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

pub const TOKEN_LIFETIME_SECONDS: u64 = 120;
const CLOCK_SKEW_SECONDS: u64 = 5;
const AUDIENCE: &str = "vmotter-monitor";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Scope {
    #[serde(rename = "metrics:read")]
    Metrics,
    #[serde(rename = "history:read")]
    History,
    #[serde(rename = "logs:read")]
    Logs,
    #[serde(rename = "logs:raw")]
    RawLogs,
    #[serde(rename = "events:read")]
    Events,
    #[serde(rename = "audit:read")]
    Audit,
    #[serde(rename = "traffic:read")]
    Traffic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeType {
    Installation,
    Project,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub iss: String,
    pub aud: String,
    pub sub: Uuid,
    pub installation_id: Uuid,
    pub scope_type: ScopeType,
    pub project_id: Option<Uuid>,
    pub scopes: BTreeSet<Scope>,
    pub session_id: Uuid,
    pub permission_version: u64,
    pub iat: u64,
    pub exp: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    alg: String,
    typ: String,
    kid: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidToken;

fn valid_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= 64
        && key_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_claims(claims: &Claims, now: u64) -> bool {
    let scope_matches = match claims.scope_type {
        ScopeType::Installation => claims.project_id.is_none(),
        ScopeType::Project => claims.project_id.is_some_and(|id| !id.is_nil()),
    };
    scope_matches
        && !claims.scopes.is_empty()
        && !claims.iss.is_empty()
        && claims.aud == AUDIENCE
        && !claims.installation_id.is_nil()
        && !claims.sub.is_nil()
        && !claims.session_id.is_nil()
        && claims.permission_version > 0
        && claims.iat <= now.saturating_add(CLOCK_SKEW_SECONDS)
        && claims.exp > now
        && claims
            .exp
            .checked_sub(claims.iat)
            .is_some_and(|ttl| (1..=TOKEN_LIFETIME_SECONDS).contains(&ttl))
}

pub fn sign(
    key: &Ed25519KeyPair,
    key_id: &str,
    mut claims: Claims,
    now: u64,
) -> Result<String, InvalidToken> {
    claims.aud = AUDIENCE.into();
    claims.iat = now;
    claims.exp = now
        .checked_add(TOKEN_LIFETIME_SECONDS)
        .ok_or(InvalidToken)?;
    if !valid_key_id(key_id) || !valid_claims(&claims, now) {
        return Err(InvalidToken);
    }
    let header = Header {
        alg: "EdDSA".into(),
        typ: "JWT".into(),
        kid: key_id.into(),
    };
    let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).map_err(|_| InvalidToken)?);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|_| InvalidToken)?);
    let body = format!("{header}.{payload}");
    let signature = URL_SAFE_NO_PAD.encode(key.sign(body.as_bytes()).as_ref());
    Ok(format!("{body}.{signature}"))
}

pub fn verify<'a>(
    token: &str,
    issuer: &str,
    installation: Uuid,
    now: u64,
    public_key: impl FnOnce(&str) -> Option<&'a [u8]>,
) -> Result<Claims, InvalidToken> {
    if token.len() > 4096 {
        return Err(InvalidToken);
    }
    let (body, signature) = token.rsplit_once('.').ok_or(InvalidToken)?;
    let (header, payload) = body.split_once('.').ok_or(InvalidToken)?;
    let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).map_err(|_| InvalidToken);
    let header: Header = serde_json::from_slice(&decode(header)?).map_err(|_| InvalidToken)?;
    if header.alg != "EdDSA" || header.typ != "JWT" || !valid_key_id(&header.kid) {
        return Err(InvalidToken);
    }
    let key = public_key(&header.kid).ok_or(InvalidToken)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(body.as_bytes(), &decode(signature)?)
        .map_err(|_| InvalidToken)?;
    let claims: Claims = serde_json::from_slice(&decode(payload)?).map_err(|_| InvalidToken)?;
    if !valid_claims(&claims, now) || claims.iss != issuer || claims.installation_id != installation
    {
        return Err(InvalidToken);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{rand::SystemRandom, signature::KeyPair};

    #[test]
    fn verifies_key_installation_issuer_and_expiry() {
        let bytes = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(bytes.as_ref()).unwrap();
        let installation = Uuid::from_u128(1);
        let claims = Claims {
            iss: "master".into(),
            aud: String::new(),
            sub: Uuid::from_u128(2),
            installation_id: installation,
            scope_type: ScopeType::Project,
            project_id: Some(Uuid::from_u128(3)),
            scopes: [Scope::Metrics].into(),
            session_id: Uuid::from_u128(4),
            permission_version: 1,
            iat: 0,
            exp: 0,
        };
        let token = sign(&key, "active", claims, 100).unwrap();
        let lookup = |kid: &str| (kid == "active").then(|| key.public_key().as_ref());
        assert_eq!(
            verify(&token, "master", installation, 219, lookup)
                .unwrap()
                .exp,
            220
        );
        assert!(verify(&token, "master", installation, 220, lookup).is_err());
        assert!(verify(&token, "other", installation, 219, lookup).is_err());
        assert!(verify(&token, "master", Uuid::nil(), 219, lookup).is_err());
        assert!(verify(&token, "master", installation, 219, |_| None).is_err());
        assert!(verify(&format!("{token}x"), "master", installation, 219, lookup).is_err());
    }
}
