use crate::{inventory::run, provision::path_argument};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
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
    ensure!(key.len() == 68, "invalid Ed25519 SSH key");
    let bytes = STANDARD.decode(key).context("invalid Ed25519 SSH key")?;
    ensure!(
        bytes.len() == 51 && bytes.starts_with(b"\0\0\0\x0bssh-ed25519\0\0\0\x20"),
        "invalid Ed25519 SSH key"
    );
    Ok(format!("ssh-ed25519 {}", STANDARD.encode(bytes)))
}

pub fn device_public_key(value: &str) -> Result<String> {
    let mut fields = value.split_whitespace();
    let algorithm = fields.next().context("missing SSH key type")?;
    if algorithm == "ssh-ed25519" {
        return ed25519_key(value);
    }
    ensure!(
        algorithm == "ssh-rsa",
        "expected an Ed25519 or RSA public key"
    );
    let encoded = fields.next().context("missing RSA public key")?;
    ensure!(encoded.len() <= 1412, "invalid RSA public key");
    let decoded = STANDARD.decode(encoded).context("invalid RSA public key")?;
    let mut blob = decoded.as_slice();
    ensure!(
        ssh_field(&mut blob)? == b"ssh-rsa",
        "invalid RSA public key type"
    );
    let exponent = positive_mpint(ssh_field(&mut blob)?)?;
    let modulus = positive_mpint(ssh_field(&mut blob)?)?;
    ensure!(
        blob.is_empty() && exponent.len() <= 4,
        "invalid RSA public key"
    );
    let exponent = exponent
        .iter()
        .fold(0u32, |value, &byte| (value << 8) | u32::from(byte));
    ensure!(exponent >= 3 && exponent % 2 == 1, "invalid RSA exponent");
    let bits = modulus.len() * 8 - modulus[0].leading_zeros() as usize;
    ensure!(
        (2048..=8192).contains(&bits),
        "use an RSA key of 2048 to 8192 bits"
    );
    ensure!(
        modulus.last().is_some_and(|byte| byte & 1 == 1),
        "invalid RSA modulus"
    );
    Ok(format!("ssh-rsa {}", STANDARD.encode(decoded)))
}

fn ssh_field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (size, bytes) = input
        .split_at_checked(4)
        .context("truncated SSH public key")?;
    let length = u32::from_be_bytes(size.try_into()?) as usize;
    let (value, remaining) = bytes
        .split_at_checked(length)
        .context("truncated SSH public key field")?;
    *input = remaining;
    Ok(value)
}

fn positive_mpint(bytes: &[u8]) -> Result<&[u8]> {
    match bytes {
        [0, next, ..] if next & 0x80 != 0 => Ok(&bytes[1..]),
        [first, ..] if *first != 0 && first & 0x80 == 0 => Ok(bytes),
        _ => anyhow::bail!("invalid RSA public key integer"),
    }
}

pub fn device_keys_script(generation: i64, keys: &[String]) -> Result<String> {
    ensure!(generation >= 0, "invalid SSH key generation");
    let mut script = format!("generation={generation}\n");
    script.push_str(include_str!("update_device_keys.sh"));
    script.push_str("cat >> \"$temporary\" <<'VMOTTER_DEVICE_KEYS'\n");
    for key in keys {
        script.push_str(&device_public_key(key)?);
        script.push('\n');
    }
    script.push_str(
        "# END VMOTTER DEVICE KEYS\nVMOTTER_DEVICE_KEYS\nmv -f -- \"$temporary\" \"$keys\"\n",
    );
    Ok(script)
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum InitialSsh {
    Key { public_key: String },
    Password { hash: String },
}

impl InitialSsh {
    pub(crate) fn validate(&mut self) -> Result<()> {
        match self {
            Self::Key { public_key } => *public_key = device_public_key(public_key)?,
            Self::Password { hash } => {
                let Some((salt, digest)) = hash.strip_prefix("$6$").and_then(|value| value.split_once('$')) else {
                    anyhow::bail!("invalid initial password hash");
                };
                let crypt_char = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'/');
                ensure!(
                    (1..=16).contains(&salt.len()) && digest.len() == 86
                        && salt.bytes().chain(digest.bytes()).all(crypt_char),
                    "invalid initial password hash"
                );
            }
        }
        Ok(())
    }

    fn cloud_config(&self) -> serde_json::Value {
        match self {
            Self::Key { public_key } => json!({
                "ssh_pwauth": false,
                "ssh_authorized_keys": [public_key],
            }),
            Self::Password { hash } => json!({
                "ssh_pwauth": true,
                "chpasswd": {
                    "expire": false,
                    "users": [{ "name": "ubuntu", "password": hash, "type": "hash" }],
                },
            }),
        }
    }
}

pub(crate) fn guest_seed(
    directory: &Path,
    id: Uuid,
    user_ca: Option<&str>,
    network_config: Option<&str>,
    key_generation: i64,
    device_keys: &[String],
    initial_ssh: Option<&InitialSsh>,
) -> Result<PathBuf> {
    let seed = directory.join(if initial_ssh.is_some() {
        "initial-ssh-seed.iso"
    } else if user_ca.is_some() {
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

    let mut config = initial_ssh.map(InitialSsh::cloud_config).unwrap_or_else(|| json!({}));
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
        let password_allowed = matches!(initial_ssh, Some(InitialSsh::Password { .. }));
        let password_auth = if password_allowed { "yes" } else { "no" };
        config["ssh_pwauth"] = json!(password_allowed);
        let managed = json!({
            "ssh_deletekeys": true,
            "ssh_keys": {
                "ed25519_private": fs::read_to_string(host_key)?,
                "ed25519_public": host_public,
            },
            "write_files": [
                {"path": "/etc/ssh/vmotter-user-ca.pub", "content": format!("{user_ca}\n")},
                {"path": "/etc/ssh/vmotter-principals/ubuntu", "content": format!("{id}\n")},
                {"path": "/etc/ssh/sshd_config.d/10-vmotter.conf", "content": format!(concat!(
                    "TrustedUserCAKeys /etc/ssh/vmotter-user-ca.pub\n",
                    "AuthorizedPrincipalsFile /etc/ssh/vmotter-principals/%u\n",
                    "PubkeyAuthentication yes\n",
                    "PasswordAuthentication {}\n",
                    "KbdInteractiveAuthentication no\n",
                    "PermitRootLogin no\n"
                ), password_auth)}
            ],
        });
        config.as_object_mut().context("invalid initial SSH configuration")?
            .extend(managed.as_object().context("invalid managed SSH configuration")?.clone());
        let mut commands = Vec::new();
        if initial_ssh.is_none() {
            commands.push(json!(["runuser", "-u", "ubuntu", "--", "sh", "-c", device_keys_script(key_generation, device_keys)?]));
        }
        commands.push(json!(["systemctl", "restart", "ssh.service"]));
        config["runcmd"] = json!(commands);
        fs::write(
            directory.join("ssh-host-key.pub"),
            format!("{host_public}\n"),
        )?;
    }
    fs::write(&user, format!("#cloud-config\n{config}\n"))?;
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
