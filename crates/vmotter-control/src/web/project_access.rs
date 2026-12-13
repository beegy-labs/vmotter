use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

const NAMESPACE: &str = "vmotter-project-default";
const DEPLOYER: &str = "vmotter-deployer";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    issuer_kubeconfig: PathBuf,
    certificate_authority: PathBuf,
    tls_server_name: String,
}

impl Settings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.issuer_kubeconfig.is_absolute() && self.certificate_authority.is_absolute(),
            "use absolute paths for the project token issuer and cluster CA"
        );
        ensure!(
            vmotter_edge::valid_hostname(&self.tls_server_name),
            "invalid project TLS server name"
        );
        Ok(())
    }
}

fn expires_within_pilot_limit(token: &str) -> Result<()> {
    let payload = token.split('.').nth(1).context("missing token claims")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    let expires = claims["exp"].as_u64().context("missing token expiration")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    ensure!(
        expires > now && expires <= now.saturating_add(20 * 60),
        "project token expiration is outside the configured limit"
    );
    Ok(())
}

async fn issue(settings: &Settings, kubectl: &FilePath, edge: &str) -> Result<Value> {
    let endpoint: Authority = edge.parse().context("invalid Kubernetes edge endpoint")?;
    ensure!(
        endpoint.port_u16().is_some() && vmotter_edge::valid_hostname(endpoint.host()),
        "invalid project Kubernetes edge address"
    );
    let ca = fs::read(&settings.certificate_authority).context("read project Kubernetes CA")?;
    ensure!(!ca.is_empty(), "project Kubernetes CA is empty");
    let output = timeout(
        Duration::from_secs(12),
        Command::new(kubectl)
            .arg("--kubeconfig")
            .arg(&settings.issuer_kubeconfig)
            .args([
                "--request-timeout=8s",
                "--namespace",
                NAMESPACE,
                "create",
                "token",
                DEPLOYER,
                "--duration=15m",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("project TokenRequest timed out")??;
    ensure!(output.status.success(), "project TokenRequest failed");
    let token = std::str::from_utf8(&output.stdout)?.trim();
    expires_within_pilot_limit(token)?;
    Ok(json!({
        "apiVersion": "v1",
        "kind": "Config",
        "current-context": NAMESPACE,
        "clusters": [{"name": "vmotter", "cluster": {
            "server": format!("https://{endpoint}"),
            "certificate-authority-data": STANDARD.encode(ca),
            "tls-server-name": settings.tls_server_name,
        }}],
        "users": [{"name": DEPLOYER, "user": {"token": token}}],
        "contexts": [{"name": NAMESPACE, "context": {
            "cluster": "vmotter", "user": DEPLOYER, "namespace": NAMESPACE,
        }}],
    }))
}

pub(super) async fn download(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !auth::same_origin(&headers) || !app.auth.accepts_session(&headers) {
        return Err((StatusCode::FORBIDDEN, "A console session is required."));
    }
    let disabled = (
        StatusCode::NOT_FOUND,
        "Project Kubernetes access is not configured.",
    );
    let settings = app.config.project_access.as_ref().ok_or(disabled)?;
    let cluster = app.config.worker_cluster.as_ref().ok_or(disabled)?;
    let edge = app.config.kubernetes_edge.as_deref().ok_or(disabled)?;
    let _permit = app.project_token_slot.try_acquire().map_err(|_| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            "A project credential is already being issued.",
        )
    })?;
    issue(settings, cluster.kubectl_path(), edge)
        .await
        .map(Json)
        .map_err(|error| {
            eprintln!("VMOtter project credential: {error:#}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "The project credential could not be issued.",
            )
        })
}
