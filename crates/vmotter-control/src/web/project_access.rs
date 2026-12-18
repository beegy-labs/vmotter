use super::vks_project_policy::{self, DEPLOYER};
use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use tokio::io::AsyncWriteExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    issuer_kubeconfig: PathBuf,
    certificate_authority: PathBuf,
    tls_server_name: String,
    #[serde(default)]
    pub(super) worker_vpcs: std::collections::BTreeSet<Uuid>,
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

fn verified_token(token: &str, namespace: &str, account_uid: Option<&str>) -> Result<()> {
    let payload = token.split('.').nth(1).context("missing token claims")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    let expires = claims["exp"].as_u64().context("missing token expiration")?;
    let now = crate::clock::epoch_seconds()?;
    ensure!(
        expires > now && expires <= now.saturating_add(20 * 60),
        "project token expiration is outside the configured limit"
    );
    if let Some(uid) = account_uid {
        let account = &claims["kubernetes.io"];
        ensure!(
            claims["sub"] == format!("system:serviceaccount:{namespace}:{DEPLOYER}")
                && account["namespace"] == namespace
                && account["serviceaccount"]["name"] == DEPLOYER
                && account["serviceaccount"]["uid"] == uid,
            "Kubernetes returned a token for another service account"
        );
    }
    Ok(())
}

async fn issue(
    settings: &Settings,
    kubectl: &FilePath,
    edge: &str,
    namespace: &str,
    account_uid: Option<&str>,
) -> Result<Value> {
    let endpoint: Authority = edge.parse().context("invalid Kubernetes edge endpoint")?;
    ensure!(
        endpoint.port_u16().is_some() && vmotter_edge::valid_hostname(endpoint.host()),
        "invalid project Kubernetes edge address"
    );
    let ca = fs::read(&settings.certificate_authority).context("read project Kubernetes CA")?;
    ensure!(!ca.is_empty(), "project Kubernetes CA is empty");
    let output = timeout(
        Duration::from_secs(12),
        project_kubectl(kubectl, &settings.issuer_kubeconfig, 8)
            .args([
                "--namespace",
                namespace,
                "create",
                "token",
                DEPLOYER,
                "--duration=15m",
            ])
            .output(),
    )
    .await
    .context("project TokenRequest timed out")??;
    ensure!(output.status.success(), "project TokenRequest failed");
    let token = std::str::from_utf8(&output.stdout)?.trim();
    verified_token(token, namespace, account_uid)?;
    Ok(worker_cluster::token_kubeconfig(
        &endpoint,
        &settings.tls_server_name,
        &STANDARD.encode(ca),
        DEPLOYER,
        token,
        Some(namespace),
    ))
}

pub(super) async fn download(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !auth::same_origin(&headers) || !app.auth.check_session(&headers).await.map_err(internal)? {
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
    let config = issue(
        settings,
        cluster.kubectl_path(),
        edge,
        PROJECT_NAMESPACE,
        None,
    )
    .await
    .map_err(|error| {
        eprintln!("VMOtter project credential: {error:#}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "The project credential could not be issued.",
        )
    })?;
    Ok(Json(config))
}

struct VpcAccess<'a> {
    settings: &'a Settings,
    kubectl: &'a FilePath,
    edge: &'a str,
}

fn configured(app: &App) -> Option<VpcAccess<'_>> {
    Some(VpcAccess {
        settings: app.config.project_access.as_ref()?,
        kubectl: app.config.worker_cluster.as_ref()?.kubectl_path(),
        edge: app.config.kubernetes_edge.as_deref()?,
    })
}

pub(super) async fn list_vpcs(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Value>, ApiError> {
    let Some(access) = configured(&app) else {
        return Ok(Json(serde_json::json!({"vpcs":[]})));
    };
    let vpcs = vks_project_policy::eligible_vpcs(&app.config, Some(project), None).await?;
    let (ready, published) = if vpcs.iter().any(|vpc| super::project_gateway::vpc_hostname(&app.config, vpc.id).is_some()) {
        let integration = app.cloudflare.clone().filter(|_| app.gateway_dns().is_some());
        task::spawn_blocking(move || -> Result<_> {
            let (generation, _) = edge::policy()?;
            let confirmation = crate::gateway_publication::current(&mut crate::storage::connect()?, generation)?;
            let now = crate::clock::epoch_seconds()?;
            let ready = confirmation.map(|snapshot| snapshot.ready_hosts(now)).unwrap_or_default();
            let published = integration.map(|cloudflare| cloudflare.status().map(|status| status.linked)).transpose()?;
            Ok((ready, published))
        }).await.map_err(internal)?.map_err(internal)?
    } else {
        Default::default()
    };
    let vpcs: Vec<_> = vpcs.into_iter().map(|vpc| {
            let gateway = super::project_gateway::vpc_hostname(&app.config, vpc.id).map(|hostname| serde_json::json!({
                "url":format!("https://{hostname}"),
                "edge_ready":ready.contains(hostname),
                "dns_published":published.as_ref().map(|names| names.contains(hostname)),
                "name":super::project_gateway::vpc_gateway_name(vpc.id),
                "namespace":super::project_gateway::GATEWAY_NAMESPACE,
                "listener":super::project_gateway::LISTENER,
            }));
            serde_json::json!({"id":vpc.id,"name":vpc.name,"namespace":vks_project_policy::namespace(vpc.id),"gateway":gateway,"pod_internet":super::project_internet::vpc_enabled(&app, vpc.id)})
        }).collect();
    Ok(Json(
        serde_json::json!({"endpoint":access.edge,"vpcs":vpcs}),
    ))
}

pub(super) async fn download_vpc(
    State(app): State<App>,
    Path(vpc): Path<Uuid>,
    headers: HeaderMap,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Value>, ApiError> {
    let missing = (
        StatusCode::NOT_FOUND,
        "VKS access is unavailable for this VPC.",
    );
    let access = configured(&app).ok_or(missing)?;
    if !auth::same_origin(&headers) || !session_matches(&app, &headers, &project).await? {
        return Err((StatusCode::FORBIDDEN, "A console session is required."));
    }
    if vks_project_policy::eligible_vpcs(&app.config, Some(project.clone()), Some(vpc))
        .await?
        .is_empty()
    {
        return Err(missing);
    }
    let _permit = app.project_token_slot.try_acquire().map_err(|_| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            "A project credential is already being issued.",
        )
    })?;
    let uid = verify_vpc_policies(&app, &project, vpc).await.map_err(|error| {
        eprintln!("VMOtter VKS policy verification for {vpc}: {error:#}");
        (StatusCode::CONFLICT, "Install and verify the VKS project policies for this VPC before requesting access.")
    })?;
    if !session_matches(&app, &headers, &project).await? {
        return Err((StatusCode::FORBIDDEN, "A console session is required."));
    }
    let config = issue(
        access.settings,
        access.kubectl,
        access.edge,
        &vks_project_policy::namespace(vpc),
        Some(&uid),
    )
    .await
    .map_err(|error| {
        eprintln!("VMOtter VKS credential for {vpc}: {error:#}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "The project credential could not be issued.",
        )
    })?;
    if !session_matches(&app, &headers, &project).await? {
        return Err((StatusCode::FORBIDDEN, "A console session is required."));
    }
    Ok(Json(config))
}

pub(super) async fn verify_vpc_policies(app: &App, project: &str, vpc: Uuid) -> Result<String> {
    let access = configured(app).context("VKS project access is not configured")?;
    let expected = vks_project_policy::manifests(project, vpc, &app.config.reserved_networks,
        super::project_gateway::vpc_hostname(&app.config, vpc));
    let observed = read_policy_set(&access, &expected).await?;
    vks_project_policy::verified_account(&expected, &observed)
}

async fn session_matches(app: &App, headers: &HeaderMap, project: &str) -> Result<bool, ApiError> {
    if project == jobs::DEFAULT_PROJECT {
        app.auth.check_session(headers).await.map_err(internal)
    } else {
        auth::project_session(headers)
            .await
            .map(|scope| scope.is_some_and(|scope| scope.0 == project))
            .map_err(internal)
    }
}

async fn read_policy_set(access: &VpcAccess<'_>, expected: &Value) -> Result<Value> {
    let input = serde_json::to_vec(expected)?;
    let mut child = project_kubectl(access.kubectl, &access.settings.issuer_kubeconfig, 8)
        .args(["get", "-f", "-", "-o", "json"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .context("Kubernetes policy request stdin unavailable")?;
    let output = timeout(Duration::from_secs(12), async move {
        stdin.write_all(&input).await?;
        drop(stdin);
        child.wait_with_output().await
    })
    .await
    .context("Kubernetes policy request timed out")??;
    ensure!(
        output.status.success(),
        "Kubernetes project policies are unavailable to the issuer"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn token_requires_the_observed_account_and_namespace() -> Result<()> {
        let account = "a11a1111-1111-4111-8111-111111111111";
        let namespace = "vmotter-project-example";
        let token = |expires, namespace, uid| {
            let claims = json!({"exp":expires,"sub":format!("system:serviceaccount:{namespace}:{DEPLOYER}"),
                "kubernetes.io":{"namespace":namespace,"serviceaccount":{"name":DEPLOYER,"uid":uid}}});
            format!(
                "header.{}.signature",
                URL_SAFE_NO_PAD.encode(claims.to_string())
            )
        };
        let now = crate::clock::epoch_seconds()?;
        assert!(
            verified_token(
                &token(now + 600, namespace, account),
                namespace,
                Some(account)
            )
            .is_ok()
        );
        assert!(
            verified_token(
                &token(now + 600, "other", account),
                namespace,
                Some(account)
            )
            .is_err()
        );
        assert!(
            verified_token(
                &token(now + 600, namespace, "recreated"),
                namespace,
                Some(account)
            )
            .is_err()
        );
        assert!(
            verified_token(
                &token(now + 3600, namespace, account),
                namespace,
                Some(account)
            )
            .is_err()
        );
        Ok(())
    }
}
