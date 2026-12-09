use crate::inventory::{Instance, instance_info, instances, run, virsh, with_network};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
struct Reservation {
    id: Uuid,
    image: PathBuf,
    #[serde(default = "legacy_profile")]
    os_profile: String,
    #[serde(default)]
    network: Option<String>,
}

fn legacy_profile() -> String {
    "ubuntu24.04".into()
}

fn initialize_root(path: &Path, image: &Path) -> Result<()> {
    if path.is_file() {
        return Ok(());
    }
    let staging = path.with_extension("tmp");
    run(
        "30s",
        "qemu-img",
        &[
            "create",
            "-f",
            "qcow2",
            "-F",
            "qcow2",
            "-b",
            path_argument(image)?,
            path_argument(&staging)?,
            "24G",
        ],
    )?;
    fs::rename(staging, path)?;
    Ok(())
}

fn initialize_data(path: &Path) -> Result<()> {
    if path.is_file() {
        return Ok(());
    }
    let staging = path.with_extension("tmp");
    run(
        "15s",
        "qemu-img",
        &["create", "-f", "qcow2", path_argument(&staging)?, "100G"],
    )?;
    fs::rename(staging, path)?;
    Ok(())
}

fn path_argument(path: &Path) -> Result<&str> {
    path.to_str()
        .context("storage and image paths must be UTF-8")
}

pub fn create(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
) -> Result<Instance> {
    validate_name(name)?;
    if let Some(network) = network {
        ensure!(
            !network.is_empty()
                && network
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
            "use a valid libvirt network name"
        );
    }
    let image = image
        .canonicalize()
        .context("locate the verified Ubuntu image")?;
    ensure!(image.is_file(), "image must be a regular file");
    fs::create_dir_all(storage).context("create VM storage directory")?;
    let storage = storage.canonicalize()?;
    ensure!(
        !path_argument(&storage)?.contains(','),
        "storage path cannot contain commas"
    );
    let domain = domain_name(&storage, name)?;
    let directory = storage.join(&domain);
    fs::create_dir_all(&directory)?;
    ensure!(
        !directory.is_symlink(),
        "the instance directory cannot be a symlink"
    );

    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("provision.lock"))?;
    lock.lock().context("lock the instance directory")?;
    let identity = directory.join("instance.json");
    let (reserved, new_reservation): (Reservation, bool) = match fs::read(&identity) {
        Ok(saved) => (
            serde_json::from_slice(&saved).context("read instance reservation")?,
            false,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            Reservation {
                id: Uuid::new_v4(),
                image: image.clone(),
                os_profile: os_profile.into(),
                network: network.map(str::to_owned),
            },
            true,
        ),
        Err(error) => return Err(error).context("open instance reservation"),
    };
    ensure!(
        reserved.image == image
            && reserved.os_profile == os_profile
            && reserved.network.as_deref() == network,
        "instance already reserved with a different image, OS profile, or network"
    );

    let id = reserved.id;
    if let Some(existing) = instances()?
        .into_iter()
        .find(|item| item.id == id || item.name == domain)
    {
        ensure!(
            existing.id == id && existing.name == domain,
            "libvirt domain conflicts with the reserved name or UUID"
        );
        return with_network(existing, network);
    }

    let network_arg = match network {
        Some(name) => {
            let active = virsh(&["net-list", "--name"])?;
            ensure!(
                active.lines().any(|item| item.trim() == name),
                "libvirt network {name} is not active"
            );
            format!("network={name},model=virtio")
        }
        None => "none".into(),
    };
    if new_reservation {
        let staging = directory.join("instance.tmp");
        fs::write(&staging, serde_json::to_vec(&reserved)?)?;
        fs::rename(staging, &identity)?;
    }

    let root = directory.join("root.qcow2");
    let data = directory.join("data.qcow2");
    initialize_root(&root, &image)?;
    initialize_data(&data)?;
    run(
        "90s",
        "virt-install",
        &[
            "--connect",
            "qemu:///system",
            "--name",
            &domain,
            "--uuid",
            &id.to_string(),
            "--vcpus",
            "2",
            "--memory",
            "4096",
            "--osinfo",
            os_profile,
            "--import",
            "--disk",
            &format!("path={},format=qcow2,bus=virtio", path_argument(&root)?),
            "--disk",
            &format!("path={},format=qcow2,bus=virtio", path_argument(&data)?),
            "--network",
            &network_arg,
            "--graphics",
            "none",
            "--noautoconsole",
            "--serial",
            &format!(
                "file,path={}",
                path_argument(&directory.join("console.log"))?
            ),
        ],
    )?;
    let instance = instance_info(id).context("libvirt did not report the newly created VM")?;
    ensure!(
        instance.name == domain,
        "libvirt name does not match the reserved VM"
    );
    with_network(instance, network)
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.len() <= 41
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
        "use a lowercase name starting with a letter (up to 41 characters)"
    );
    Ok(())
}

fn domain_name(storage: &Path, name: &str) -> Result<String> {
    let current = format!("vmotter-{name}");
    let legacy = format!("beegy-{name}");
    // Existing reservations preserve their libvirt names and UUIDs.
    if storage.join(&legacy).join("instance.json").try_exists()? {
        ensure!(
            !storage.join(&current).join("instance.json").try_exists()?,
            "both current and legacy reservations exist for {name}"
        );
        return Ok(legacy);
    }
    Ok(current)
}

#[derive(Clone, Copy)]
pub enum PowerAction {
    Start,
    Stop,
    Reboot,
}

pub fn power(name: &str, storage: &Path, action: PowerAction) -> Result<Instance> {
    validate_name(name)?;
    let storage = storage.canonicalize()?;
    let domain = domain_name(&storage, name)?;
    let directory = storage.join(&domain);
    ensure!(
        !directory.is_symlink(),
        "the instance directory cannot be a symlink"
    );

    let lock = OpenOptions::new()
        .write(true)
        .open(directory.join("provision.lock"))
        .context("find the lock for a VMOtter-managed instance")?;
    lock.lock().context("lock the instance directory")?;
    let reserved: Reservation = serde_json::from_slice(&fs::read(directory.join("instance.json"))?)
        .context("read instance reservation")?;
    let instance = instance_info(reserved.id)?;
    ensure!(
        instance.name == domain,
        "libvirt name does not match the reserved VM"
    );
    let id = reserved.id.to_string();

    match (action, instance.state.as_str()) {
        (PowerAction::Start, "running") | (PowerAction::Stop, "shut off") => return Ok(instance),
        (PowerAction::Start, "shut off") => {
            virsh(&["start", &id])?;
        }
        (PowerAction::Stop, "running" | "in shutdown") => {
            if instance.state == "running" {
                virsh(&["shutdown", &id, "--mode", "acpi"])?;
            }
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let observed = instance_info(reserved.id)?;
                if observed.state == "shut off" {
                    return Ok(observed);
                }
                ensure!(
                    Instant::now() < deadline,
                    "shutdown requested, but libvirt still reports {}",
                    observed.state
                );
                thread::sleep(Duration::from_secs(1));
            }
        }
        (PowerAction::Reboot, "running") => {
            virsh(&["reboot", &id, "--mode", "acpi"])?;
        }
        _ => anyhow::bail!("power operation is unavailable in state {}", instance.state),
    }
    instance_info(reserved.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_project_names_but_keeps_existing_reservations() -> Result<()> {
        let path = std::env::temp_dir().join(format!("vmotter-name-test-{}", Uuid::new_v4()));
        let result = (|| -> Result<()> {
            assert_eq!(domain_name(&path, "smoke")?, "vmotter-smoke");
            let old = path.join("beegy-smoke");
            fs::create_dir_all(&old)?;
            fs::write(old.join("instance.json"), "{}")?;
            assert_eq!(domain_name(&path, "smoke")?, "beegy-smoke");
            let new = path.join("vmotter-smoke");
            fs::create_dir(&new)?;
            fs::write(new.join("instance.json"), "{}")?;
            assert!(domain_name(&path, "smoke").is_err());
            Ok(())
        })();
        if path.exists() {
            fs::remove_dir_all(path)?;
        }
        result
    }
}
