use crate::auth::Auth;
use anyhow::{Context, Result, ensure};
use axum::{
    extract::ws::{Message, WebSocket},
    http::HeaderMap,
};
use std::{
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    sync::Semaphore,
    time::{interval, sleep, timeout},
};
use uuid::Uuid;
use vmotter_worker::ed25519_key;

pub(crate) struct Access {
    authority: PathBuf,
    pub(crate) public: String,
    pub(crate) slots: Arc<Semaphore>,
}

pub(crate) struct Target {
    pub(crate) id: Uuid,
    pub(crate) ip: Ipv4Addr,
    pub(crate) host_key: String,
}

impl Access {
    pub(crate) fn load(authority: PathBuf) -> Result<Self> {
        ensure!(authority.is_absolute(), "configure an absolute SSH CA path");
        let output = std::process::Command::new("ssh-keygen")
            .args(["-y", "-P", "", "-f"])
            .arg(&authority)
            .output()?;
        ensure!(output.status.success(), "could not load the SSH CA key");
        let public = ed25519_key(std::str::from_utf8(&output.stdout)?)?;
        Ok(Self {
            authority,
            public,
            slots: Arc::new(Semaphore::new(8)),
        })
    }

    pub(crate) async fn sign(&self, public_key: &Path, id: Uuid) -> Result<()> {
        let identity = Uuid::new_v4().to_string();
        let output = timeout(
            Duration::from_secs(5),
            Command::new("ssh-keygen")
                .arg("-q")
                .arg("-s")
                .arg(&self.authority)
                .args([
                    "-I",
                    &identity,
                    "-n",
                    &id.to_string(),
                    "-V",
                    "-30s:+5m",
                    "-O",
                    "clear",
                    "-O",
                    "permit-pty",
                ])
                .arg(public_key)
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            output.status.success(),
            "could not sign the SSH session key"
        );
        Ok(())
    }

    pub(crate) async fn certificate(&self, key: &str, id: Uuid) -> Result<String> {
        let session = tempfile::tempdir()?;
        let public = session.path().join("key.pub");
        fs::write(&public, format!("{key}\n"))?;
        self.sign(&public, id).await?;
        Ok(fs::read_to_string(session.path().join("key-cert.pub"))?)
    }

    pub(crate) async fn transport(
        target: Target,
        auth: Arc<Auth>,
        headers: HeaderMap,
        socket: &mut WebSocket,
    ) -> Result<()> {
        let mut guest =
            timeout(Duration::from_secs(8), TcpStream::connect((target.ip, 22))).await??;
        let mut output = [0; 8192];
        let mut heartbeat = interval(Duration::from_secs(15));
        let lifetime = sleep(Duration::from_secs(30 * 60));
        tokio::pin!(lifetime);
        loop {
            tokio::select! {
                received = socket.recv() => {
                    if !auth.accepts_session(&headers) { break; }
                    match received {
                        Some(Ok(Message::Binary(data))) => timeout(Duration::from_secs(10), guest.write_all(&data)).await??,
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    }
                }
                size = guest.read(&mut output) => {
                    let size = size?;
                    if size == 0 { break; }
                    timeout(Duration::from_secs(10), socket.send(Message::Binary(output[..size].to_vec().into()))).await??;
                }
                _ = heartbeat.tick() => {
                    if !auth.accepts_session(&headers) { break; }
                    timeout(Duration::from_secs(10), socket.send(Message::Ping(Default::default()))).await??;
                }
                _ = &mut lifetime => break,
            }
        }
        Ok(())
    }

    async fn guest_command(
        &self,
        target: &Target,
        terminal: bool,
    ) -> Result<(tempfile::TempDir, Command)> {
        let session = tempfile::tempdir()?;
        let key = session.path().join("key");
        let known = session.path().join("known_hosts");
        let generated = timeout(
            Duration::from_secs(5),
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&key)
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            generated.status.success(),
            "could not generate an SSH session key"
        );
        self.sign(&key.with_extension("pub"), target.id).await?;
        let alias = target.id.to_string();
        fs::write(&known, format!("{alias} {}\n", target.host_key))?;
        let mut command = Command::new("ssh");
        command
            .arg(if terminal { "-tt" } else { "-T" })
            .args(["-F", "/dev/null", "-e", "none", "-i"])
            .arg(&key)
            .arg("-o")
            .arg(format!(
                "CertificateFile={}",
                session.path().join("key-cert.pub").display()
            ))
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", known.display()))
            .arg("-o")
            .arg(format!("HostKeyAlias={alias}"))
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
                "ConnectTimeout=8",
                "-o",
                "HostKeyAlgorithms=ssh-ed25519",
                "--",
            ])
            .arg(format!("ubuntu@{}", target.ip));
        Ok((session, command))
    }

    pub(crate) async fn apply_device_keys(
        &self,
        target: Target,
        generation: i64,
        public_keys: &[String],
    ) -> Result<()> {
        let script = vmotter_worker::device_keys_script(generation, public_keys)?;
        let (_session, mut command) = self.guest_command(&target, false).await?;
        let mut child = command
            .arg("sh -s")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("start SSH key synchronization")?;
        let mut stdin = child
            .stdin
            .take()
            .context("open SSH key synchronization input")?;
        timeout(Duration::from_secs(12), async move {
            stdin.write_all(script.as_bytes()).await?;
            drop(stdin);
            let status = child.wait().await?;
            ensure!(
                status.success(),
                "guest rejected SSH key synchronization ({status})"
            );
            Ok(())
        })
        .await?
    }

    pub(crate) async fn terminal(
        &self,
        target: Target,
        auth: Arc<Auth>,
        headers: HeaderMap,
        socket: &mut WebSocket,
        size: (u16, u16),
    ) -> Result<()> {
        let (_session, mut command) = self.guest_command(&target, true).await?;
        let (rows, cols) = size;
        let remote = format!("stty rows {rows} cols {cols}; exec \"$SHELL\" -l");
        let mut child = command
            .arg(remote)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("start OpenSSH")?;
        let mut stdin = child.stdin.take().context("open SSH input")?;
        let mut stdout = child.stdout.take().context("open SSH output")?;
        let mut stderr = child.stderr.take().context("open SSH diagnostic stream")?;
        let mut output = [0; 8192];
        let mut diagnostic = [0; 2048];
        let mut stderr_open = true;
        let mut ready = false;
        let mut heartbeat = interval(Duration::from_secs(15));
        let lifetime = sleep(Duration::from_secs(30 * 60));
        tokio::pin!(lifetime);
        loop {
            tokio::select! {
                received = socket.recv() => {
                    if !auth.accepts_session(&headers) { break; }
                    match received {
                        Some(Ok(Message::Binary(data))) => timeout(Duration::from_secs(10), stdin.write_all(&data)).await??,
                        Some(Ok(Message::Text(data))) => timeout(Duration::from_secs(10), stdin.write_all(data.as_bytes())).await??,
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    }
                }
                size = stdout.read(&mut output) => {
                    let size = size?;
                    if size == 0 {
                        let status = timeout(Duration::from_secs(2), child.wait()).await??;
                        ensure!(status.code() != Some(255), "SSH could not open a guest session");
                        break;
                    }
                    if !ready {
                        timeout(Duration::from_secs(10), socket.send(Message::Text("ready".into()))).await??;
                        ready = true;
                    }
                    timeout(Duration::from_secs(10), socket.send(Message::Binary(output[..size].to_vec().into()))).await??;
                }
                size = stderr.read(&mut diagnostic), if stderr_open => {
                    let size = size?;
                    stderr_open = size != 0;
                    if stderr_open {
                        timeout(Duration::from_secs(10), socket.send(Message::Binary(diagnostic[..size].to_vec().into()))).await??;
                    }
                }
                _ = heartbeat.tick() => {
                    if !auth.accepts_session(&headers) { break; }
                    timeout(Duration::from_secs(10), socket.send(Message::Ping(Default::default()))).await??;
                }
                _ = &mut lifetime => break,
            }
        }
        Ok(())
    }
}
