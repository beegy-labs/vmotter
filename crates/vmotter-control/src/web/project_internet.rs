use super::{ApiError, App, PROJECT_NAMESPACE, auth, project_kubectl, vks_project_policy};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

const POLICY: &str = "project-internet-egress";
const MANAGED_ANNOTATION: &str = "vmotter.io/pod-egress-managed";
const MANIFEST: &str = include_str!("../../../../examples/kubernetes-project/internet-egress.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    kubectl: PathBuf,
    kubeconfig: PathBuf,
    #[serde(default)]
    vpcs: HashSet<Uuid>,
}

impl Settings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.kubectl.is_absolute() && self.kubeconfig.is_absolute(),
            "use absolute paths for the Pod internet executable and kubeconfig"
        );
        Ok(())
    }

    async fn command(&self, namespace: &str, args: &[&str]) -> Result<std::process::Output> {
        timeout(
            Duration::from_secs(12),
            project_kubectl(&self.kubectl, &self.kubeconfig, 8)
                .args(["--namespace", namespace])
                .args(args)
                .output(),
        )
        .await
        .context("project internet policy request timed out")?
        .context("run project internet policy request")
    }

    async fn policy(&self, namespace: &str) -> Result<Value> {
        let output = self
            .command(namespace, &["get", "networkpolicy", POLICY, "-o", "json"])
            .await?;
        ensure!(
            output.status.success(),
            "could not read the project internet policy"
        );
        let value: Value = serde_json::from_slice(&output.stdout)?;
        ensure!(
            value["metadata"]["namespace"] == namespace
                && value["metadata"]["name"] == POLICY
                && value["metadata"]["annotations"][MANAGED_ANNOTATION] == "true",
            "project internet policy is not managed by VMOtter"
        );
        Ok(value)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Shared,
    Internal,
}

impl Mode {
    fn spec(self) -> Value {
        let mut manifest: Value =
            serde_json::from_str(MANIFEST).expect("embedded internet policy JSON");
        let mut spec = manifest["spec"].take();
        if self == Self::Internal {
            spec.as_object_mut()
                .expect("embedded internet policy spec")
                .remove("egress");
        }
        spec
    }

    fn current(policy: &Value) -> Result<Self> {
        let mut spec = policy["spec"].clone();
        if let Some(egress) = spec
            .as_object_mut()
            .and_then(|spec| spec.get("egress"))
            .and_then(Value::as_array)
            && egress.is_empty()
        {
            spec.as_object_mut()
                .expect("policy spec object")
                .remove("egress");
        }
        [Self::Shared, Self::Internal]
            .into_iter()
            .find(|mode| mode.spec() == spec)
            .context("unsupported project internet policy rules")
    }
}

#[derive(Serialize)]
pub(super) struct Status {
    mode: Mode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    mode: Mode,
}

fn settings(app: &App) -> Result<&Settings, ApiError> {
    app.config.project_internet.as_ref().ok_or((
        StatusCode::NOT_FOUND,
        "Project internet control is not configured.",
    ))
}

fn unavailable(error: anyhow::Error) -> ApiError {
    eprintln!("VMOtter project internet: {error:#}");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Project internet policy is unavailable.",
    )
}

pub(super) async fn status(State(app): State<App>) -> Result<Json<Status>, ApiError> {
    read(settings(&app)?, PROJECT_NAMESPACE).await
}

async fn read(settings: &Settings, namespace: &str) -> Result<Json<Status>, ApiError> {
    let policy = settings.policy(namespace).await.map_err(unavailable)?;
    Ok(Json(Status {
        mode: Mode::current(&policy).map_err(unavailable)?,
    }))
}

pub(super) async fn change(
    State(app): State<App>,
    Json(input): Json<Change>,
) -> Result<Json<Status>, ApiError> {
    let settings = settings(&app)?;
    if input.mode == Mode::Shared {
        let managed: bool = tokio::task::spawn_blocking(|| -> Result<_> {
            Ok(crate::storage::connect()?.query_one(
                "SELECT EXISTS (SELECT 1 FROM vmotter.worker_group WHERE project_id='default' AND subnet_id IS NOT NULL AND retired_at IS NULL)",
                &[],
            )?.get(0))
        })
        .await
        .context("check managed VKS worker groups")
        .map_err(unavailable)?
        .map_err(unavailable)?;
        if managed {
            super::vks_network::verify_workload_guard(&app)
                .await
                .map_err(unavailable)?;
        }
    }
    update(settings, PROJECT_NAMESPACE, input.mode).await
}

pub(super) fn vpc_enabled(app: &App, vpc: Uuid) -> bool {
    app.config
        .project_internet
        .as_ref()
        .is_some_and(|settings| settings.vpcs.contains(&vpc))
}

async fn vpc_settings(app: &App, project: String, vpc: Uuid) -> Result<&Settings, ApiError> {
    let settings = settings(app)?;
    if !settings.vpcs.contains(&vpc)
        || vks_project_policy::eligible_vpcs(&app.config, Some(project), Some(vpc))
            .await?
            .is_empty()
    {
        return Err((
            StatusCode::NOT_FOUND,
            "Project internet control is not configured.",
        ));
    }
    Ok(settings)
}

pub(super) async fn vpc_status(
    State(app): State<App>,
    Path(vpc): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
) -> Result<Json<Status>, ApiError> {
    read(
        vpc_settings(&app, project, vpc).await?,
        &vks_project_policy::namespace(vpc),
    )
    .await
}

pub(super) async fn vpc_change(
    State(app): State<App>,
    Path(vpc): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    Json(input): Json<Change>,
) -> Result<Json<Status>, ApiError> {
    let settings = vpc_settings(&app, project.clone(), vpc).await?;
    if input.mode == Mode::Shared {
        super::project_access::verify_vpc_policies(&app, &project, vpc)
            .await
            .map_err(unavailable)?;
    }
    update(settings, &vks_project_policy::namespace(vpc), input.mode).await
}

pub(super) fn extend_vpc_bundle(bundle: &mut Value, vpc: Uuid) {
    const OPERATOR: &str =
        include_str!("../../../../examples/kubernetes-project/internet-operator.yaml");
    let namespace = vks_project_policy::namespace(vpc);
    let mut policy: Value = serde_json::from_str(MANIFEST).expect("embedded internet policy JSON");
    let mut operator: Value =
        serde_json::from_str(OPERATOR).expect("embedded internet operator JSON");
    let objects = operator["items"]
        .as_array_mut()
        .expect("internet operator resource list");
    policy["spec"] = Mode::Internal.spec();
    objects.push(policy);
    for object in objects.iter_mut() {
        object["metadata"]["namespace"] = json!(namespace);
    }
    bundle["items"]
        .as_array_mut()
        .expect("VKS policy list")
        .append(objects);
}

async fn update(
    settings: &Settings,
    namespace: &str,
    mode: Mode,
) -> Result<Json<Status>, ApiError> {
    let policy = settings.policy(namespace).await.map_err(unavailable)?;
    if Mode::current(&policy).map_err(unavailable)? == mode {
        return Ok(Json(Status { mode }));
    }
    let patch = json!([
        {"op":"test", "path":"/metadata/resourceVersion", "value":policy["metadata"]["resourceVersion"]},
        {"op":"replace", "path":"/spec", "value":mode.spec()},
    ]);
    let output = settings
        .command(
            namespace,
            &[
                "patch",
                "networkpolicy",
                POLICY,
                "--type=json",
                "--patch",
                &patch.to_string(),
            ],
        )
        .await
        .map_err(unavailable)?;
    if !output.status.success() {
        let current = settings.policy(namespace).await.map_err(unavailable)?;
        if current["metadata"]["resourceVersion"] != policy["metadata"]["resourceVersion"] {
            return Err((
                StatusCode::CONFLICT,
                "Project internet policy changed. Refresh and try again.",
            ));
        }
        return Err(unavailable(anyhow::anyhow!(
            "Kubernetes rejected the project internet update"
        )));
    }
    let current = settings.policy(namespace).await.map_err(unavailable)?;
    let observed = Mode::current(&current).map_err(unavailable)?;
    if observed != mode {
        return Err((
            StatusCode::CONFLICT,
            "Project internet policy changed. Refresh and try again.",
        ));
    }
    Ok(Json(Status { mode }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpc_bundle_starts_internal_and_grants_only_the_managed_policy() {
        let vpc = Uuid::new_v4();
        let mut bundle = json!({"items": []});
        extend_vpc_bundle(&mut bundle, vpc);
        let items = bundle["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert!(
            items
                .iter()
                .all(|item| item["metadata"]["namespace"] == vks_project_policy::namespace(vpc))
        );
        assert_eq!(items[0]["rules"][0]["resourceNames"], json!([POLICY]));
        assert_eq!(items[0]["rules"][0]["verbs"], json!(["get", "patch"]));
        assert_eq!(Mode::current(&items[2]).unwrap(), Mode::Internal);
    }

    #[test]
    fn recognize_both_profiles_and_reject_foreign_network_rules() {
        let mut policy: Value = serde_json::from_str(MANIFEST).unwrap();
        assert_eq!(Mode::current(&policy).unwrap(), Mode::Shared);
        policy["spec"] = Mode::Internal.spec();
        assert_eq!(Mode::current(&policy).unwrap(), Mode::Internal);
        policy["spec"]["egress"] = json!([]);
        assert_eq!(Mode::current(&policy).unwrap(), Mode::Internal);
        policy["spec"]["podSelector"] = json!({"matchLabels":{"app":"web"}});
        assert!(Mode::current(&policy).is_err());
        policy["spec"] = Mode::Shared.spec();
        policy["spec"]["egress"][0]["to"][0]["ipBlock"]["except"] = json!([]);
        assert!(Mode::current(&policy).is_err());
    }
}
