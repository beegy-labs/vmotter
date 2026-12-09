use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs, process::Command, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest, http::Uri},
};
use uuid::Uuid;

#[derive(Deserialize)]
struct Certificate {
    certificate: String,
    host_key: String,
    vm_id: Uuid,
}

struct Session<'a> {
    agent: ureq::Agent,
    origin: &'a str,
    cookie: String,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        let _ = self
            .agent
            .post(format!("{}/api/logout", self.origin))
            .header("Origin", self.origin)
            .header("Cookie", &self.cookie)
            .send_empty();
    }
}

pub(crate) fn connect(console: &str, instance: &str) -> Result<()> {
    let console = console.trim_end_matches('/');
    let uri: Uri = console.parse().context("enter the HTTPS console URL")?;
    ensure!(
        uri.scheme_str() == Some("https")
            && uri.path_and_query().is_none_or(|path| path.as_str() == "/")
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@')),
        "enter only the HTTPS console origin"
    );
    let agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .max_redirects_will_error(true)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    let password = rpassword::prompt_password("VMOtter admin password: ")?;
    let login = agent
        .post(format!("{console}/api/login"))
        .header("Origin", console)
        .send_json(json!({"username": "admin", "password": password}))
        .context("sign in to the VMOtter console")?;
    let cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .filter(|value| {
            value
                .strip_prefix("__Host-vmotter_session=")
                .is_some_and(|token| Uuid::parse_str(token).is_ok())
        })
        .context("the console did not return a session")?
        .to_owned();
    let session = Session {
        agent,
        origin: console,
        cookie,
    };
    let jobs: Vec<Value> = session
        .agent
        .get(format!("{console}/api/instances"))
        .header("Cookie", &session.cookie)
        .call()?
        .body_mut()
        .read_json()?;
    let mut matches = jobs.iter().filter(|job| {
        job["name"].as_str() == Some(instance)
            || job["id"].as_str() == Some(instance)
            || job["result"]["id"].as_str() == Some(instance)
    });
    let job = matches.next().context("VM not found")?;
    ensure!(
        matches.next().is_none(),
        "more than one VM has that name; specify the VM UUID"
    );
    ensure!(
        job["managed_ssh"].as_bool() == Some(true),
        "managed SSH was not configured for this VM"
    );
    let id = Uuid::parse_str(job["id"].as_str().context("missing instance record")?)?;

    let files = tempfile::tempdir()?;
    let key = files.path().join("key");
    let public = files.path().join("key.pub");
    let cert_path = files.path().join("key-cert.pub");
    let known = files.path().join("known_hosts");
    let generated = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .context("run ssh-keygen")?;
    ensure!(
        generated.success(),
        "could not generate the temporary SSH key"
    );
    let certificate: Certificate = session
        .agent
        .post(format!("{console}/api/instances/{id}/ssh/certificate"))
        .header("Origin", console)
        .header("Cookie", &session.cookie)
        .send_json(json!({"public_key": fs::read_to_string(&public)?}))
        .context("request a VM SSH certificate")?
        .body_mut()
        .read_json()?;
    let host_key = vmotter_worker::ed25519_key(&certificate.host_key)?;
    fs::write(&cert_path, certificate.certificate)?;
    fs::write(&known, format!("{} {host_key}\n", certificate.vm_id))?;

    let transport = format!(
        "wss://{}/api/instances/{id}/ssh/transport",
        uri.authority().context("missing console hostname")?
    );
    let status = Command::new("ssh")
        .args(["-F", "/dev/null", "-i"])
        .arg(&key)
        .arg("-o")
        .arg(format!("CertificateFile={}", cert_path.display()))
        .arg("-o")
        .arg(format!("UserKnownHostsFile={}", known.display()))
        .arg("-o")
        .arg(format!("HostKeyAlias={}", certificate.vm_id))
        .args([
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UpdateHostKeys=no",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "IdentityAgent=none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "HostKeyAlgorithms=ssh-ed25519",
            "-o",
            "ProxyCommand=exec \"$VMOTTER_SSH_CLIENT\" ssh-proxy",
            "--",
            "ubuntu@vmotter-guest",
        ])
        .env("VMOTTER_SSH_CLIENT", env::current_exe()?)
        .env("VMOTTER_SSH_ORIGIN", console)
        .env("VMOTTER_SSH_TRANSPORT", transport)
        .env("VMOTTER_SSH_COOKIE", &session.cookie)
        .status()
        .context("run OpenSSH")?;
    ensure!(status.success(), "OpenSSH exited with {status}");
    Ok(())
}

pub(crate) fn proxy() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let mut request = env::var("VMOTTER_SSH_TRANSPORT")?.into_client_request()?;
        request
            .headers_mut()
            .insert("origin", env::var("VMOTTER_SSH_ORIGIN")?.parse()?);
        request
            .headers_mut()
            .insert("cookie", env::var("VMOTTER_SSH_COOKIE")?.parse()?);
        let (mut ws, _) =
            tokio::time::timeout(Duration::from_secs(15), connect_async(request)).await??;
        let mut stdin = tokio::io::stdin();
        let mut stdout = tokio::io::stdout();
        let mut input = [0; 8192];
        loop {
            tokio::select! {
                size = stdin.read(&mut input) => {
                    let size = size?;
                    if size == 0 { break; }
                    ws.send(Message::Binary(input[..size].to_vec().into())).await?;
                }
                message = ws.next() => match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        stdout.write_all(&bytes).await?;
                        stdout.flush().await?;
                    }
                    Some(Ok(Message::Ping(_))) => ws.flush().await?,
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(error)) => return Err(error.into()),
                    _ => {}
                }
            }
        }
        Ok(())
    });
    runtime.shutdown_background();
    result
}
