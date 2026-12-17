use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    pub(crate) image: String,
    pub(crate) image_sha256: String,
    pub(crate) kubernetes: String,
    #[serde(default, rename = "vcpus", skip_serializing)]
    _legacy_vcpus: Option<u32>,
    #[serde(default, rename = "memory_mib", skip_serializing)]
    _legacy_memory_mib: Option<u32>,
    openyurt: String,
    containerd: String,
    cni: String,
}
pub(crate) type Catalog = BTreeMap<String, Release>;

pub(crate) fn template_release<'a>(
    catalog: &'a Catalog,
    configured: Option<&str>,
) -> Result<Option<&'a Release>> {
    match configured {
        Some(id) => catalog
            .get(id)
            .map(Some)
            .with_context(|| format!("worker template release {id} is not in worker_releases")),
        None => Ok(catalog.values().next()),
    }
}

impl Release {
    pub(crate) fn supports_server(&self, server: &str) -> bool {
        let upstream = server
            .split_once(['-', '+'])
            .map_or(server, |(base, _)| base);
        match (parse_version(&self.kubernetes), parse_version(upstream)) {
            (Ok(worker), Ok(api)) => worker[..2] == api[..2] && worker <= api,
            _ => false,
        }
    }

    fn validate(&self) -> Result<()> {
        parse_version(&self.kubernetes).context("invalid Kubernetes version")?;
        ensure!(
            self.image_sha256.len() == 64
                && self
                    .image_sha256
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "set the lowercase SHA-256 of the worker image"
        );
        ensure!(
            [&self.openyurt, &self.containerd, &self.cni]
                .iter()
                .all(|value| !value.trim().is_empty() && value.len() <= 128),
            "set explicit versions for OpenYurt, containerd, and the CNI"
        );
        Ok(())
    }
}

fn parse_version(value: &str) -> Result<[u32; 3]> {
    let version = value.strip_prefix('v').unwrap_or(value);
    let parts = version
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()?;
    let [major, minor, patch] = parts[..] else {
        anyhow::bail!("use an exact major.minor.patch version");
    };
    ensure!(major == 1, "configure a Kubernetes 1.x release");
    Ok([major, minor, patch])
}

pub(crate) fn rollout_stages(
    catalog: &Catalog,
    current: &str,
    target: &str,
) -> Result<Vec<String>> {
    let source = catalog
        .get(current)
        .context("current worker release is not published")?;
    let destination = catalog
        .get(target)
        .context("target worker release is not published")?;
    let source = parse_version(&source.kubernetes)?;
    let destination = parse_version(&destination.kubernetes)?;
    ensure!(
        destination >= source,
        "worker Kubernetes downgrades are unsupported"
    );
    if current == target {
        return Ok(Vec::new());
    }
    let mut stages = Vec::new();
    for minor in source[1].saturating_add(1)..destination[1] {
        let intermediate = catalog
            .iter()
            .filter_map(|(id, release)| Some((parse_version(&release.kubernetes).ok()?, id)))
            .filter(|(version, _)| version[1] == minor)
            .max()
            .with_context(|| format!("no published Kubernetes 1.{minor} worker release"))?;
        stages.push(intermediate.1.clone());
    }
    stages.push(target.to_owned());
    Ok(stages)
}

pub(crate) fn register(releases: &Catalog, image_available: impl Fn(&str) -> bool) -> Result<()> {
    if releases.is_empty() {
        return Ok(());
    }
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    for (id, release) in releases {
        ensure!(
            id.len() <= 63
                && id.starts_with(|c: char| c.is_ascii_alphanumeric())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
            "invalid worker release name {id}"
        );
        release
            .validate()
            .with_context(|| format!("validate worker release {id}"))?;
        ensure!(
            image_available(&release.image),
            "worker release {id} references an unavailable image"
        );
        let spec = serde_json::to_value(release)?;
        tx.execute(
            "INSERT INTO vmotter.worker_releases (id, spec) VALUES ($1, $2)
             ON CONFLICT (id) DO NOTHING",
            &[&id, &spec],
        )?;
        let stored: serde_json::Value = tx
            .query_one(
                "SELECT spec - 'vcpus' - 'memory_mib' FROM vmotter.worker_releases WHERE id = $1",
                &[&id],
            )?
            .get(0);
        ensure!(
            stored == spec,
            "worker release {id} is immutable; publish under a new name"
        );
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str) -> Release {
        serde_json::from_value(serde_json::json!({
            "image": "ubuntu-workers", "image_sha256": "a".repeat(64),
            "kubernetes": version, "openyurt": "1.7.0", "containerd": "2.1.0", "cni": "1.0"
        }))
        .unwrap()
    }

    #[test]
    fn selects_the_explicit_release_for_a_new_worker_template() {
        let catalog = Catalog::from([
            ("legacy".to_owned(), release("1.34.9")),
            ("vks-1-38-0".to_owned(), release("1.38.0")),
        ]);
        let selected = template_release(&catalog, Some("vks-1-38-0"))
            .unwrap()
            .unwrap();
        assert_eq!(selected.kubernetes, "1.38.0");
        assert!(selected.supports_server("v1.38.0"));
        assert!(!selected.supports_server("v1.37.3"));
        assert!(template_release(&catalog, Some("missing")).is_err());
        assert_eq!(
            template_release(&catalog, None)
                .unwrap()
                .unwrap()
                .kubernetes,
            "1.34.9"
        );
        assert!(template_release(&Catalog::new(), None).unwrap().is_none());
    }

    #[test]
    fn selects_each_intermediate_minor_and_keeps_the_requested_target() {
        let mut catalog = Catalog::from([
            ("old".to_owned(), release("1.34.2")),
            ("mid-1".to_owned(), release("1.35.1")),
            ("mid-2".to_owned(), release("v1.35.2")),
            ("target".to_owned(), release("1.36.0")),
            ("newest".to_owned(), release("1.36.2")),
        ]);
        assert_eq!(
            rollout_stages(&catalog, "old", "target").unwrap(),
            ["mid-2", "target"]
        );
        assert!(rollout_stages(&catalog, "target", "old").is_err());
        catalog.remove("mid-1");
        catalog.remove("mid-2");
        assert!(rollout_stages(&catalog, "old", "target").is_err());
    }

    #[test]
    fn requires_each_stages_minor_and_a_sufficient_server_patch() {
        let first = release("1.35.2");
        let next = release("1.36.0");
        assert!(!first.supports_server("v1.34.9"));
        assert!(!first.supports_server("v1.35.1"));
        assert!(first.supports_server("v1.35.2"));
        assert!(first.supports_server("v1.35.3+k3s1"));
        assert!(!next.supports_server("v1.35.3"));
        assert!(next.supports_server("v1.36.0"));
    }
}
