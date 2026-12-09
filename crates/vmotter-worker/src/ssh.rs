use crate::{inventory::run, provision::path_argument};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub fn ed25519_key(value: &str) -> Result<String> {
    let mut fields = value.split_whitespace();
    ensure!(
        fields.next() == Some("ssh-ed25519"),
        "expected an Ed25519 SSH key"
    );
    let key = fields.next().context("missing Ed25519 SSH key")?;
    ensure!(
        key.len() == 68
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+/".contains(&c)),
        "invalid Ed25519 SSH key"
    );
    Ok(format!("ssh-ed25519 {key}"))
}

pub(crate) fn guest_seed(
    directory: &Path,
    id: Uuid,
    user_ca: Option<&str>,
    network_config: Option<&str>,
) -> Result<PathBuf> {
    let seed = directory.join(if user_ca.is_some() {
        "ssh-seed.iso"
    } else {
        "network-seed.iso"
    });
    if seed.is_file() {
        return Ok(seed);
    }

    let files = tempfile::tempdir_in(directory)?;
    let user = files.path().join("user-data");
    let meta = files.path().join("meta-data");
    let network = files.path().join("network-config");
    let image = files.path().join("seed.iso");

    if let Some(user_ca) = user_ca {
        let host_key = files.path().join("host-key");
        run(
            "15s",
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                path_argument(&host_key)?,
            ],
        )?;
        let host_public = ed25519_key(&fs::read_to_string(host_key.with_extension("pub"))?)?;
        let config = json!({
            "ssh_pwauth": false,
            "ssh_deletekeys": true,
            "ssh_keys": {
                "ed25519_private": fs::read_to_string(host_key)?,
                "ed25519_public": host_public,
            },
            "write_files": [
                {"path": "/etc/ssh/vmotter-user-ca.pub", "content": format!("{user_ca}\n")},
                {"path": "/etc/ssh/vmotter-principals/ubuntu", "content": format!("{id}\n")},
                {"path": "/etc/ssh/sshd_config.d/10-vmotter.conf", "content": concat!(
                    "TrustedUserCAKeys /etc/ssh/vmotter-user-ca.pub\n",
                    "AuthorizedPrincipalsFile /etc/ssh/vmotter-principals/%u\n",
                    "PubkeyAuthentication yes\n",
                    "PasswordAuthentication no\n",
                    "KbdInteractiveAuthentication no\n",
                    "PermitRootLogin no\n"
                )}
            ],
            "runcmd": [["systemctl", "restart", "ssh.service"]]
        });
        fs::write(&user, format!("#cloud-config\n{config}\n"))?;
        fs::write(
            directory.join("ssh-host-key.pub"),
            format!("{host_public}\n"),
        )?;
    } else {
        fs::write(&user, "#cloud-config\n")?;
    }
    fs::write(&meta, format!("instance-id: {id}\n"))?;

    let mut args = Vec::new();
    if let Some(config) = network_config {
        fs::write(&network, config)?;
        args.extend(["--network-config", path_argument(&network)?]);
    }
    args.extend([
        path_argument(&image)?,
        path_argument(&user)?,
        path_argument(&meta)?,
    ]);
    run("15s", "cloud-localds", &args)?;
    fs::set_permissions(&image, fs::Permissions::from_mode(0o600))?;
    fs::rename(image, &seed)?;
    Ok(seed)
}
