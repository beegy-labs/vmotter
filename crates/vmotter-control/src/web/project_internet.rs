use super::{ApiError, App, PROJECT_NAMESPACE, project_kubectl};
use anyhow::{Context, Result, ensure};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::time::timeout;

const POLICY: &str = "project-internet-egress";
const MANAGED_ANNOTATION: &str = "vmotter.io/pod-egress-managed";
const MANIFEST: &str = include_str!("../../../../examples/kubernetes-project/internet-egress.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    kubectl: PathBuf,
    kubeconfig: PathBuf,
}

impl Settings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.kubectl.is_absolute() && self.kubeconfig.is_absolute(),
            "use absolute paths for the Pod internet executable and kubeconfig"
        );
        Ok(())
    }

    async fn command(&self, args: &[&str]) -> Result<std::process::Output> {
        timeout(
            Duration::from_secs(12),
            project_kubectl(&self.kubectl, &self.kubeconfig, 8)
                .args(["--namespace", PROJECT_NAMESPACE])
                .args(args)
                .output(),
        )
        .await
        .context("project internet policy request timed out")?
        .context("run project internet policy request")
    }

    async fn policy(&self) -> Result<Value> {
        let output = self
            .command(&["get", "networkpolicy", POLICY, "-o", "json"])
            .await?;
        ensure!(
            output.status.success(),
            "could not read the project internet policy"
        );
        let value: Value = serde_json::from_slice(&output.stdout)?;
        ensure!(
            value["metadata"]["namespace"] == PROJECT_NAMESPACE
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
    let policy = settings(&app)?.policy().await.map_err(unavailable)?;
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
                "SELECT EXISTS (SELECT 1 FROM vmotter.worker_group WHERE project_id='default' AND subnet_id IS NOT NULL)",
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
    let policy = settings.policy().await.map_err(unavailable)?;
    if Mode::current(&policy).map_err(unavailable)? == input.mode {
        return Ok(Json(Status { mode: input.mode }));
    }
    let patch = json!([
        {"op":"test", "path":"/metadata/resourceVersion", "value":policy["metadata"]["resourceVersion"]},
        {"op":"replace", "path":"/spec", "value":input.mode.spec()},
    ]);
    let output = settings
        .command(&[
            "patch",
            "networkpolicy",
            POLICY,
            "--type=json",
            "--patch",
            &patch.to_string(),
        ])
        .await
        .map_err(unavailable)?;
    if !output.status.success() {
        let current = settings.policy().await.map_err(unavailable)?;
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
    let current = settings.policy().await.map_err(unavailable)?;
    let mode = Mode::current(&current).map_err(unavailable)?;
    if mode != input.mode {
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
