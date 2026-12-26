mod lifecycle;
pub use lifecycle::{PowerAction, power, ensure_worker_running, delete, inspect_failed_vks_worker};
use crate::capacity::{DEFAULT_CPU_ALLOCATION_PERCENT, VmSize, capacity_with_cpu_allocation};
use crate::inventory::{Instance, instance_info, instances, run, virsh, with_network};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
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
    #[serde(default)]
    bridge_attachment: Option<crate::bridge_policy::Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    management_routes: Option<Vec<crate::ManagementRoute>>,
    #[serde(default)]
    size: VmSize,
    #[serde(default)]
    lan_network: Option<String>,
    #[serde(default)]
    internal_only_gateway: Option<std::net::Ipv4Addr>,
    #[serde(default)]
    ssh_user_ca: Option<String>,
    #[serde(default)]
    ssh_key_generation: i64,
    #[serde(default)]
    ssh_device_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_ssh: Option<crate::InitialSsh>,
}

fn legacy_profile() -> String {
    "ubuntu24.04".into()
}

fn initialize_root(path: &Path, image: &Path, gib: u32) -> Result<()> {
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
            &format!("{gib}G"),
        ],
    )?;
    fs::rename(staging, path)?;
    Ok(())
}

fn initialize_data(path: &Path, gib: u32) -> Result<()> {
    if path.is_file() {
        return Ok(());
    }
    let staging = path.with_extension("tmp");
    run(
        "15s",
        "qemu-img",
        &[
            "create",
            "-f",
            "qcow2",
            path_argument(&staging)?,
            &format!("{gib}G"),
        ],
    )?;
    fs::rename(staging, path)?;
    Ok(())
}

pub(crate) fn path_argument(path: &Path) -> Result<&str> {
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
    create_with_size(
        name,
        image,
        storage,
        os_profile,
        network,
        VmSize::default(),
        None,
    )
}

pub fn create_with_size(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
    size: VmSize,
    lan_network: Option<&str>,
) -> Result<Instance> {
    create_with_cpu_allocation(
        name,
        image,
        storage,
        os_profile,
        network,
        size,
        lan_network,
        DEFAULT_CPU_ALLOCATION_PERCENT,
    )
}

pub fn create_with_cpu_allocation(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
    size: VmSize,
    lan_network: Option<&str>,
    cpu_allocation_percent: u16,
) -> Result<Instance> {
    create_with_ssh(
        name,
        image,
        storage,
        os_profile,
        network,
        size,
        lan_network,
        cpu_allocation_percent,
        None,
    )
}

pub fn create_with_ssh(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
    size: VmSize,
    lan_network: Option<&str>,
    cpu_allocation_percent: u16,
    ssh_user_ca: Option<&str>,
) -> Result<Instance> {
    create_with_ssh_keys(
        name,
        image,
        storage,
        os_profile,
        network,
        size,
        lan_network,
        cpu_allocation_percent,
        ssh_user_ca,
        0,
        &[],
    )
}

pub fn create_with_ssh_keys(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
    size: VmSize,
    lan_network: Option<&str>,
    cpu_allocation_percent: u16,
    ssh_user_ca: Option<&str>,
    ssh_key_generation: i64,
    ssh_device_keys: &[String],
) -> Result<Instance> {
    create_with_network_policy(
        name,
        image,
        storage,
        os_profile,
        network,
        size,
        lan_network,
        cpu_allocation_percent,
        ssh_user_ca,
        ssh_key_generation,
        ssh_device_keys,
        None,
    )
}

pub fn create_with_network_policy(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
    size: VmSize,
    lan_network: Option<&str>,
    cpu_allocation_percent: u16,
    ssh_user_ca: Option<&str>,
    ssh_key_generation: i64,
    ssh_device_keys: &[String],
    internal_only_gateway: Option<std::net::Ipv4Addr>,
) -> Result<Instance> {
    create_with_guest_login(
        name,
        image,
        storage,
        os_profile,
        network,
        size,
        lan_network,
        cpu_allocation_percent,
        ssh_user_ca,
        ssh_key_generation,
        ssh_device_keys,
        internal_only_gateway,
        None,
        None,
        None,
    )
}

pub fn create_on_bridge(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    size: VmSize,
    cpu_allocation_percent: u16,
    policy: &Path,
    interface: &str,
    management_network: Option<&str>,
    management_routes: &[crate::ManagementRoute],
    ssh_user_ca: Option<&str>,
    ssh_key_generation: i64,
    ssh_device_keys: &[String],
) -> Result<Instance> {
    create_with_guest_login(
        name,
        image,
        storage,
        os_profile,
        management_network,
        size,
        None,
        cpu_allocation_percent,
        ssh_user_ca,
        ssh_key_generation,
        ssh_device_keys,
        None,
        Some((policy, interface)),
        management_network.map(|_| management_routes),
        None,
    )
}

pub fn create_with_guest_login(
    name: &str,
    image: &Path,
    storage: &Path,
    os_profile: &str,
    network: Option<&str>,
    size: VmSize,
    lan_network: Option<&str>,
    cpu_allocation_percent: u16,
    ssh_user_ca: Option<&str>,
    ssh_key_generation: i64,
    ssh_device_keys: &[String],
    internal_only_gateway: Option<std::net::Ipv4Addr>,
    bridge_policy: Option<(&Path, &str)>,
    management_routes: Option<&[crate::ManagementRoute]>,
    mut initial_ssh: Option<crate::InitialSsh>,
) -> Result<Instance> {
    if let Some(login) = &mut initial_ssh {
        ensure!(ssh_device_keys.is_empty() && ssh_key_generation == 0, "initial guest login cannot use managed device key synchronization");
        login.validate()?;
    }
    ensure!(
        ssh_key_generation >= 0 && (ssh_user_ca.is_some() || ssh_device_keys.is_empty()),
        "registered device keys require managed SSH"
    );
    let ssh_device_keys = ssh_device_keys
        .iter()
        .map(|key| crate::ssh::device_public_key(key))
        .collect::<Result<Vec<_>>>()?;
    validate_name(name)?;
    size.validate()?;
    let ssh_user_ca = ssh_user_ca.map(crate::ssh::ed25519_key).transpose()?;
    ensure!(
        ssh_user_ca.is_none() || network.is_some() || bridge_policy.is_some(),
        "managed SSH requires a private network"
    );
    for network in [network, lan_network].into_iter().flatten() {
        ensure!(
            !network.is_empty()
                && network
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
            "use a valid libvirt network name"
        );
    }
    ensure!(
        lan_network.is_none() || (network.is_some() && lan_network != network),
        "a LAN interface requires a separate private network"
    );
    if let Some(gateway) = internal_only_gateway {
        ensure!(
            network.is_some() && lan_network.is_none() && gateway.is_private(),
            "internal-only VMs require a private gateway and one private interface"
        );
        virsh(&["nwfilter-dumpxml", "vmotter-internal-only"])
            .context("install the VMOtter internal-only network filter on this worker")?;
    }
    let image = image
        .canonicalize()
        .context("locate the verified Ubuntu image")?;
    ensure!(image.is_file(), "image must be a regular file");
    fs::create_dir_all(storage).context("create VM storage directory")?;
    let storage = storage.canonicalize()?;
    let _vks_placement_lock = if vks_reservation_name(name) {
        let lock = vks_placement_lock(&storage,name)?;
        ensure!(storage.join(format!(".vks-retired-{name}")).symlink_metadata().is_err_and(
            |error| error.kind()==std::io::ErrorKind::NotFound), "VKS worker reservation was retired");
        Some(lock)
    } else {
        None
    };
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
    let prepared = bridge_policy
        .map(|(policy, interface)| crate::bridge_policy::prepare_attachment(policy, interface))
        .transpose()?;
    let attachment = prepared.as_ref().map(|(attachment, _)| attachment);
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
                bridge_attachment: attachment.cloned(),
                management_routes: management_routes.map(<[_]>::to_vec),
                size,
                lan_network: lan_network.map(str::to_owned),
                internal_only_gateway,
                ssh_user_ca: ssh_user_ca.clone(),
                ssh_key_generation,
                ssh_device_keys,
                initial_ssh: initial_ssh.clone(),
            },
            true,
        ),
        Err(error) => return Err(error).context("open instance reservation"),
    };
    ensure!(
        reserved.image == image
            && reserved.os_profile == os_profile
            && reserved.network.as_deref() == network
            && reserved.bridge_attachment.as_ref() == attachment
            && reserved.management_routes.as_deref() == management_routes
            && reserved.size == size
            && reserved.lan_network.as_deref() == lan_network
            && reserved.internal_only_gateway == internal_only_gateway
            && reserved.initial_ssh == initial_ssh,
        "instance already reserved with different provisioning settings"
    );

    let host_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(storage.join(".provision.lock"))?;
    host_lock.lock().context("lock worker capacity")?;
    let id = reserved.id;
    if let Some(existing) = instances()?
        .into_iter()
        .find(|item| item.id == id || item.name == domain)
    {
        ensure!(
            existing.id == id && existing.name == domain,
            "libvirt domain conflicts with the reserved name or UUID"
        );
        if let Some((_, rules)) = &prepared {
            crate::bridge_policy::apply_rules(rules, false)?;
        }
        return provisioned(existing, &reserved, &directory);
    }

    ensure!(
        capacity_with_cpu_allocation(cpu_allocation_percent)?.fits(size),
        "worker no longer has enough available vCPU or memory"
    );

    if network.is_some() {
        let active = virsh(&["net-list", "--name"])?;
        for name in [network, lan_network].into_iter().flatten() {
            ensure!(
                active.lines().any(|item| item.trim() == name),
                "libvirt network {name} is not active"
            );
        }
    }
    let mut private_interface = network.map_or_else(
        || "none".into(),
        |name| format!("network={name},model=virtio"),
    );
    if let Some(port) = &attachment {
        private_interface = format!(
            "bridge={},model=virtio,mac={},target.dev={},link.state=down",
            port.bridge, port.mac, port.interface
        );
    }
    if internal_only_gateway.is_some() {
        private_interface.push_str(",filterref.filter=vmotter-internal-only");
    }

    let mut lan_interface = None;
    let mut network_config = None;
    if let (Some(port), Some(management)) = (&attachment, network) {
        let mtu = port.mtu.context("VKS data NIC requires a verified VXLAN MTU")?;
        let management_mac = guest_mac(id, 0x0a);
        ensure!(!port.mac.eq_ignore_ascii_case(&management_mac), "management and data NICs must have different addresses");
        lan_interface = Some(format!("network={management},model=virtio,mac={management_mac}"));
        network_config = Some(crate::guest_network::vks_netplan(
            &management_mac,
            &port.mac,
            mtu,
            management_routes.context("missing management route configuration")?,
        )?);
    } else if let Some((port, mtu)) = attachment.and_then(|port| port.mtu.map(|mtu| (port, mtu))) {
        network_config = Some(format!(
            "version: 2\nethernets:\n  data:\n    match: {{macaddress: '{}'}}\n    set-name: data0\n    mtu: {mtu}\n    accept-ra: false\n    dhcp4: true\n",
            port.mac
        ));
    } else if let Some(lan) = lan_network {
        let private_mac = guest_mac(id, 0x02);
        let lan_mac = guest_mac(id, 0x06);
        private_interface.push_str(&format!(",mac={private_mac}"));
        lan_interface = Some(format!("network={lan},model=virtio,mac={lan_mac}"));
        network_config = Some(format!(
            "version: 2\nethernets:\n  private:\n    match: {{macaddress: '{private_mac}'}}\n    dhcp4: true\n    dhcp4-overrides: {{route-metric: 100}}\n  lan:\n    match: {{macaddress: '{lan_mac}'}}\n    dhcp4: true\n    dhcp4-overrides: {{route-metric: 200, use-dns: false}}\n"
        ));
    }
    if new_reservation {
        let mut staging = tempfile::NamedTempFile::new_in(&directory)?;
        staging.write_all(&serde_json::to_vec(&reserved)?)?;
        staging.as_file().sync_all()?;
        staging.persist(&identity)?;
    }

    let seed_arg = if reserved.initial_ssh.is_some() || reserved.ssh_user_ca.is_some() || network_config.is_some() {
        let seed = crate::ssh::guest_seed(
            &directory,
            id,
            reserved.ssh_user_ca.as_deref(),
            network_config.as_deref(),
            reserved.ssh_key_generation,
            &reserved.ssh_device_keys,
            reserved.initial_ssh.as_ref(),
        )?;
        Some(format!(
            "path={},device=cdrom,readonly=on",
            path_argument(&seed)?
        ))
    } else {
        None
    };

    let root = directory.join("root.qcow2");
    let data = directory.join("data.qcow2");
    initialize_root(&root, &image, size.root_disk_gib)?;
    initialize_data(&data, size.data_disk_gib)?;
    let vcpus = size.vcpus.to_string();
    let memory = size.memory_mib.to_string();
    let root_arg = format!("path={},format=qcow2,bus=virtio", path_argument(&root)?);
    let data_arg = format!("path={},format=qcow2,bus=virtio", path_argument(&data)?);
    let console_arg = format!(
        "file,path={}",
        path_argument(&directory.join("console.log"))?
    );
    let uuid = id.to_string();
    let mut args = vec![
        "--connect",
        "qemu:///system",
        "--name",
        &domain,
        "--uuid",
        &uuid,
        "--vcpus",
        &vcpus,
        "--memory",
        &memory,
        "--osinfo",
        os_profile,
        "--import",
        "--disk",
        &root_arg,
        "--disk",
        &data_arg,
        "--network",
        &private_interface,
        "--graphics",
        "none",
        "--noautoconsole",
        "--serial",
        &console_arg,
    ];
    if let Some(lan_interface) = &lan_interface {
        args.extend(["--network", lan_interface]);
    }
    let dhcp_parameter = internal_only_gateway.map(|gateway| {
        format!("xpath.set=./devices/interface/filterref/parameter[2]/@value={gateway}")
    });
    if let Some(dhcp_parameter) = &dhcp_parameter {
        args.extend([
            "--xml",
            "xpath.set=./devices/interface/filterref/parameter[1]/@name=CTRL_IP_LEARNING",
            "--xml",
            "xpath.set=./devices/interface/filterref/parameter[1]/@value=dhcp",
            "--xml",
            "xpath.set=./devices/interface/filterref/parameter[2]/@name=DHCPSERVER",
            "--xml",
            dhcp_parameter,
        ]);
    }
    if let Some(seed_arg) = &seed_arg {
        args.extend(["--disk", seed_arg]);
    }
    if let Some((_, rules)) = &prepared {
        crate::bridge_policy::apply_rules(rules, false)?;
    }
    run("90s", "virt-install", &args)?;
    let instance = instance_info(id).context("libvirt did not report the newly created VM")?;
    ensure!(
        instance.name == domain,
        "libvirt name does not match the reserved VM"
    );
    provisioned(instance, &reserved, &directory)
}

fn provisioned(instance: Instance, reserved: &Reservation, directory: &Path) -> Result<Instance> {
    if let Some(gateway) = reserved.internal_only_gateway {
        let filter = format!(
            "/domain/devices[count(interface)=1]/interface/filterref[@filter='vmotter-internal-only'][parameter[@name='CTRL_IP_LEARNING' and @value='dhcp']][parameter[@name='DHCPSERVER' and @value='{gateway}']]"
        );
        let id = instance.id.to_string();
        let definition = virsh(&["dumpxml", &id, "--inactive", "--xpath", &filter])?;
        ensure!(
            definition.contains("<filterref"),
            "internal-only VM has no matching interface filter"
        );
    }
    let mut instance = with_network(
        instance,
        reserved.network.as_deref(),
        reserved.lan_network.as_deref(),
    )?;
    if let Some(port) = &reserved.bridge_attachment {
        let id = instance.id.to_string();
        let interface_count = if reserved.network.is_some() { 2 } else { 1 };
        let interface = format!(
            "/domain/devices[count(interface)={interface_count}]/interface[@type='bridge'][source/@bridge='{}'][target/@dev='{}'][mac/@address='{}']",
            port.bridge, port.interface, port.mac,
        );
        let inactive = format!("{interface}[link/@state='down']");
        ensure!(
            virsh(&["dumpxml", &id, "--inactive", "--xpath", &inactive])?.contains("<interface"),
            "managed bridge requires a matching persistent disconnected NIC"
        );
        if instance.state == "running" {
            ensure!(
                virsh(&["dumpxml", &id, "--xpath", &interface])?.contains("<interface"),
                "running NIC does not match the managed bridge reservation"
            );
            virsh(&["domif-setlink", &id, &port.mac, "up"])?;
        }
        instance.management_mac = instance.private_mac.replace(port.mac.clone());
    }
    if reserved.ssh_user_ca.is_some() {
        instance.ssh_host_key = Some(crate::ssh::ed25519_key(&fs::read_to_string(
            directory.join("ssh-host-key.pub"),
        )?)?);
    }
    Ok(instance)
}

fn guest_mac(id: Uuid, prefix: u8) -> String {
    let value = id.as_bytes();
    format!(
        "{prefix:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        value[0], value[1], value[2], value[3], value[4]
    )
}

pub const MAX_VM_NAME_LENGTH: usize = 41;

pub fn valid_vm_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= MAX_VM_NAME_LENGTH
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        valid_vm_name(name),
        "use a lowercase name starting with a letter (up to {MAX_VM_NAME_LENGTH} characters)"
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

fn vks_reservation_name(name: &str) -> bool {
    name.strip_prefix("w-").is_some_and(|id| {
        id.len()==32 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn vks_placement_lock(storage: &Path, name: &str) -> Result<fs::File> {
    let path = storage.join(format!(".vks-placement-{name}"));
    // A privileged creation attempt may have left a read-only lock before it
    // wrote the VM directory. Inspect and create must still lock the same inode.
    let lock = match OpenOptions::new().create_new(true).write(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut options = OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(not(unix))]
            ensure!(path.symlink_metadata()?.is_file(), "invalid VKS placement lock");
            options.read(true).open(&path)?
        }
        Err(error) => return Err(error.into()),
    };
    let held = lock.metadata()?;
    ensure!(held.is_file(), "invalid VKS placement lock");
    #[cfg(unix)]
    ensure!(std::os::unix::fs::MetadataExt::nlink(&held) == 1, "invalid linked VKS lock");
    lock.lock().context("lock the VKS worker reservation")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = path.symlink_metadata()?;
        ensure!(
            current.nlink() == 1 && (held.dev(), held.ino()) == (current.dev(), current.ino()),
            "VKS placement lock changed"
        );
    }
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn placement_uses_the_same_read_only_lock_and_rejects_links() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let storage = tempfile::tempdir()?;
        let name = format!("w-{}", Uuid::new_v4().simple());
        let path = storage.path().join(format!(".vks-placement-{name}"));
        drop(vks_placement_lock(storage.path(), &name)?);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
        let lock = vks_placement_lock(storage.path(), &name)?;
        let other = fs::File::open(&path)?;
        assert!(matches!(
            other.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(lock);
        other.try_lock()?;
        drop(other);
        fs::rename(&path, storage.path().join("real"))?;
        fs::hard_link(storage.path().join("real"), &path)?;
        assert!(vks_placement_lock(storage.path(), &name).is_err());
        fs::remove_file(&path)?;
        symlink("real", &path)?;
        assert!(vks_placement_lock(storage.path(), &name).is_err());
        Ok(())
    }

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
