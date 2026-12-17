use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::process::Command;
use uuid::Uuid;

#[derive(Serialize)]
pub struct Instance {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) private_mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lan_mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) management_mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ssh_host_key: Option<String>,
}

pub(crate) fn run(duration: &str, program: &str, args: &[&str]) -> Result<String> {
    let result = Command::new("timeout")
        .args([duration, program])
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("run {program} using GNU timeout"))?;
    ensure!(
        result.status.success(),
        "{program} {} failed ({}): {}",
        args.first().copied().unwrap_or_default(),
        result.status,
        String::from_utf8_lossy(&result.stderr).trim()
    );
    String::from_utf8(result.stdout).with_context(|| format!("decode {program} output"))
}

pub(crate) fn virsh(args: &[&str]) -> Result<String> {
    let mut command = vec!["--connect", "qemu:///system"];
    command.extend_from_slice(args);
    run("15s", "virsh", &command)
}

pub fn instances() -> Result<Vec<Instance>> {
    let mut instances = Vec::new();
    for value in virsh(&["list", "--all", "--uuid"])?.split_whitespace() {
        let id = Uuid::parse_str(value).context("read libvirt domain UUID")?;
        instances.push(instance_info(id)?);
    }
    instances.sort_unstable_by_key(|instance| instance.id);
    Ok(instances)
}

pub(crate) fn instance_info(id: Uuid) -> Result<Instance> {
    let info = virsh(&["dominfo", &id.to_string()])?;
    let field = |key| {
        info.lines()
            .filter_map(|line| line.split_once(':'))
            .find_map(|(name, content)| (name.trim() == key).then_some(content.trim()))
            .with_context(|| format!("libvirt did not return {key} for {id}"))
    };
    Ok(Instance {
        id,
        name: field("Name")?.into(),
        state: field("State")?.into(),
        private_mac: None,
        lan_mac: None,
        management_mac: None,
        ssh_host_key: None,
    })
}

pub(crate) fn with_network(
    mut instance: Instance,
    network: Option<&str>,
    lan_network: Option<&str>,
) -> Result<Instance> {
    if network.is_none() && lan_network.is_none() {
        return Ok(instance);
    }
    // A managed bridge appears as type "bridge" in live XML and as the
    // configured libvirt network in the persistent definition.
    let interfaces = virsh(&["domiflist", &instance.id.to_string(), "--inactive"])?;
    let mac = |network: &str| {
        interfaces
            .lines()
            .find_map(|line| {
                let columns: Vec<_> = line.split_whitespace().collect();
                match columns.as_slice() {
                    [_, "network", source, _, mac] if *source == network => Some(mac.to_string()),
                    _ => None,
                }
            })
            .with_context(|| format!("libvirt did not report a MAC address on {network}"))
    };
    instance.private_mac = network.map(mac).transpose()?;
    instance.lan_mac = lan_network.map(mac).transpose()?;
    Ok(instance)
}
