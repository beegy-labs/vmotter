use super::{Reservation, domain_name, provisioned, validate_name, vks_placement_lock, vks_reservation_name};
use crate::inventory::{Instance, instance_info, instances, virsh};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub enum PowerAction {
    Start,
    Stop,
    Reboot,
}

pub fn power(name: &str, storage: &Path, action: PowerAction) -> Result<Instance> {
    power_checked(name, storage, action, None)
}

/// Keep a Kubernetes worker running and enable it at host boot.
pub fn ensure_worker_running(name: &str, storage: &Path, expected_id: Uuid) -> Result<Instance> {
    power_checked(name, storage, PowerAction::Start, Some(expected_id))
}

fn power_checked(
    name: &str,
    storage: &Path,
    action: PowerAction,
    managed_worker: Option<Uuid>,
) -> Result<Instance> {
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
    ensure!(
        managed_worker.is_none_or(|expected| expected == reserved.id),
        "reserved VM UUID does not match the Kubernetes worker"
    );
    let instance = instance_info(reserved.id)?;
    ensure!(
        instance.name == domain,
        "libvirt name does not match the reserved VM"
    );
    let id = reserved.id.to_string();
    let running = |instance: Instance| {
        if let Some(port) = &reserved.bridge_attachment {
            crate::bridge_policy::restore_attachment(port)?;
            return provisioned(instance, &reserved, &directory);
        }
        Ok(instance)
    };

    if managed_worker.is_some() {
        virsh(&["autostart", &id]).context("enable automatic start of the Kubernetes worker VM")?;
    }

    match (action, instance.state.as_str()) {
        (PowerAction::Start, "running") => return running(instance),
        (PowerAction::Stop, "shut off") => return Ok(instance),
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
    running(instance_info(reserved.id)?)
}

/// Delete only a guest with the exact recorded VMOtter reservation.
pub fn delete(name: &str, storage: &Path, expected_id: Uuid) -> Result<()> {
    validate_name(name)?;
    let storage = storage.canonicalize()?;
    let directory = storage.join(domain_name(&storage, name)?);
    let retired = storage.join(format!(".deleted-{expected_id}"));
    ensure!(
        !directory.is_symlink() && !retired.is_symlink(),
        "instance paths must not be symlinks"
    );

    let lock = match OpenOptions::new()
        .write(true)
        .open(directory.join("provision.lock"))
    {
        Ok(lock) => lock,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && !directory.try_exists()? =>
        {
            ensure!(
                !virsh(&["list", "--all", "--uuid"])?
                    .split_whitespace()
                    .any(|uuid| uuid == expected_id.to_string()),
                "refusing to delete a domain without its reservation"
            );
            return remove_retired(&retired);
        }
        Err(error) => return Err(error).context("find the managed instance lock"),
    };
    lock.lock().context("lock the instance directory")?;
    if !directory.try_exists()? {
        return remove_retired(&retired);
    }
    let reserved: Reservation =
        serde_json::from_slice(&fs::read(directory.join("instance.json"))?)?;
    ensure!(
        reserved.id == expected_id,
        "instance UUID no longer matches its reservation"
    );

    if let Some(instance) = instances()?
        .into_iter()
        .find(|instance| instance.id == expected_id)
    {
        ensure!(
            directory
                .file_name()
                .is_some_and(|name| name == instance.name.as_str()),
            "libvirt name no longer matches the VM reservation"
        );
        let id = expected_id.to_string();
        if instance.state != "shut off" {
            virsh(&["destroy", &id]).context("stop the guest before deleting it")?;
        }
        virsh(&["undefine", &id, "--nvram"]).context("remove the managed VM definition")?;
    }

    // Keep the reservation until the domain is gone. Renaming makes cleanup
    // retryable even if removing disk files fails partway through.
    ensure!(
        !retired.try_exists()?,
        "the VM already has a pending storage cleanup"
    );
    fs::rename(&directory, &retired).context("retire the managed VM disks")?;
    remove_retired(&retired)
}

/// Reidentify a failed worker using its original port reservation, or fence a vacant name.
pub fn inspect_failed_vks_worker(name: &str, storage: &Path, bridge: &str, tap: &str, mac: &str) -> Result<Option<Uuid>> {
    ensure!(vks_reservation_name(name),"expected a managed VKS reservation name");
    let storage = storage.canonicalize()?;
    let _lock = vks_placement_lock(&storage,name)?;
    let domains = virsh(&["list","--all","--name"])?;
    let domain = format!("vmotter-{name}");
    let directory = storage.join(&domain);
    let legacy = format!("beegy-{name}");
    let is_missing = |path: &Path| path.symlink_metadata().is_err_and(
        |error| error.kind()==std::io::ErrorKind::NotFound);
    let listed = |expected: &str| domains.lines().any(|line| line.trim()==expected);
    ensure!(is_missing(&storage.join(&legacy)) && !listed(&legacy),"conflicting legacy VKS reservation");
    let existing = if is_missing(&directory) {
        ensure!(!listed(&domain),"VKS domain has no storage reservation");
        None
    } else {
        let identity = directory.join("instance.json");
        ensure!(directory.symlink_metadata()?.is_dir() && identity.symlink_metadata()?.is_file(),
            "VKS worker storage has no regular identity record");
        let reserved: Reservation = serde_json::from_slice(&fs::read(identity)?)?;
        let attachment = reserved.bridge_attachment.context("VKS reservation has no managed port")?;
        ensure!(attachment.bridge==bridge && attachment.interface==tap && attachment.mac.eq_ignore_ascii_case(mac)
            && bridge.starts_with("vmo_") && tap.starts_with("vmp_")
            && bridge.bytes().chain(tap.bytes()).all(|byte| byte.is_ascii_alphanumeric() || byte==b'_')
            && mac.len()==17 && mac.bytes().all(|byte| byte.is_ascii_hexdigit() || byte==b':'),
            "VKS reservation port does not match");
        let uuid = reserved.id.to_string();
        let has_domain = virsh(&["list","--all","--uuid"])?.split_whitespace().any(|id| id==uuid);
        ensure!(has_domain && listed(&domain),"VKS reservation has no matching libvirt domain");
        ensure!(instance_info(reserved.id)?.name==domain,"VKS domain name changed");
        let nic = format!("/domain/devices/interface[@type='bridge'][source/@bridge='{bridge}'][target/@dev='{tap}'][mac/@address='{}']", attachment.mac);
        ensure!(virsh(&["dumpxml",&uuid,"--inactive","--xpath",&nic])?.contains("<interface"),
            "VKS libvirt NIC differs from its reservation");
        let disks = virsh(&["domblklist",&uuid,"--inactive","--details"])?;
        for name in ["root.qcow2","data.qcow2"] {
            let disk = directory.join(name);
            ensure!(disk.symlink_metadata()?.is_file() && disks.lines().any(|line| {
                let mut columns = line.split_whitespace();
                columns.next()==Some("file") && columns.next()==Some("disk")
                    && columns.next().is_some()
                    && columns.collect::<Vec<_>>().join(" ") == disk.to_string_lossy()
            }), "VKS domain disk differs from the original storage reservation");
        }
        Some(reserved.id)
    };
    let fence_path = storage.join(format!(".vks-retired-{name}"));
    match OpenOptions::new().write(true).create_new(true).open(&fence_path) {
        Ok(fence) => fence.sync_all()?,
        Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists => {
            ensure!(fence_path.symlink_metadata()?.is_file(),"invalid VKS retirement fence");
        }
        Err(error) => return Err(error.into()),
    }
    fs::File::open(storage)?.sync_all()?;
    Ok(existing)
}

fn remove_retired(retired: &Path) -> Result<()> {
    match fs::remove_dir_all(retired) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("remove the retired VM storage"),
    }
}
