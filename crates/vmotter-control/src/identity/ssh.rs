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
    process::{ExitStatus, Stdio},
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

const SESSION_HEARTBEAT: Duration = Duration::from_secs(15);
const SESSION_LIFETIME: Duration = Duration::from_secs(30 * 60);
const SESSION_IO_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const WORKER_BOOTSTRAP_CONFLICT: &str =
    "Existing Kubernetes bootstrap files do not match the managed worker.";

#[derive(Debug)]
struct GuestBootstrapExit(ExitStatus);

impl std::fmt::Display for GuestBootstrapExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "guest bootstrap command failed ({})", self.0)
    }
}

impl std::error::Error for GuestBootstrapExit {}

fn worker_script(body: &str) -> String {
    format!(
        "sudo -n flock -w 5 /run/vmotter-kubeadm.lock /bin/sh -c '{}'",
        body.replace('\'', "'\"'\"'"),
    )
}

fn spawn_guest_stdin(command: &mut Command, script: &str) -> std::io::Result<tokio::process::Child> {
    command
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

async fn session_ping(socket: &mut WebSocket, auth: &Auth, headers: &HeaderMap) -> Result<bool> {
    if !auth.check_session(headers).await? {
        return Ok(false);
    }
    timeout(
        SESSION_IO_TIMEOUT,
        socket.send(Message::Ping(Default::default())),
    )
    .await??;
    Ok(true)
}

pub(crate) const PASSWORD_USER: &str = "vmotter-access";
const PASSWORD_ACCOUNT_DESCRIPTION: &str = "VMOtter SSH access";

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

pub(crate) fn valid_probe_hostname(host: &str) -> bool {
    host.contains('.') && vmotter_edge::valid_hostname(host) && host.parse::<Ipv4Addr>().is_err()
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
        let mut heartbeat = interval(SESSION_HEARTBEAT);
        let lifetime = sleep(SESSION_LIFETIME);
        tokio::pin!(lifetime);
        loop {
            tokio::select! {
                received = socket.recv() => {
                    if !auth.check_session(&headers).await.unwrap_or(false) { break; }
                    match received {
                        Some(Ok(Message::Binary(data))) => timeout(SESSION_IO_TIMEOUT, guest.write_all(&data)).await??,
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    }
                }
                size = guest.read(&mut output) => {
                    let size = size?;
                    if size == 0 { break; }
                    timeout(SESSION_IO_TIMEOUT, socket.send(Message::Binary(output[..size].to_vec().into()))).await??;
                }
                _ = heartbeat.tick() => {
                    if !session_ping(socket, &auth, &headers).await? { break; }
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

    pub(crate) async fn internet_status(
        &self,
        target: &Target,
        host: &str,
    ) -> Result<&'static str> {
        ensure!(
            valid_probe_hostname(host),
            "invalid internet probe hostname"
        );
        let (_session, mut command) = self.guest_command(target, false).await?;
        let script = format!(
            "command -v getent >/dev/null && command -v curl >/dev/null && command -v timeout >/dev/null || exit 3; \
             timeout 4s getent ahostsv4 '{host}' >/dev/null || exit 1; \
             curl -q -4 --noproxy '*' --proto '=https' --silent --max-time 6 --output /dev/null 'https://{host}/' || exit 2"
        );
        let status = timeout(
            Duration::from_secs(20),
            command
                .arg(script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await??;
        Ok(match status.code() {
            Some(0) => "connected",
            Some(1) => "dns_failed",
            Some(2) => "https_failed",
            _ => "unverified",
        })
    }

    pub(crate) async fn worker_node_ip(
        &self,
        target: &Target,
        interface: &str,
    ) -> Result<Ipv4Addr> {
        let (_session, mut command) = self.guest_command(target, false).await?;
        let output = timeout(
            Duration::from_secs(12),
            command
                .args([
                    "ip", "-j", "-4", "address", "show", "dev", interface, "scope", "global",
                ])
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            output.status.success(),
            "could not read the worker network interface"
        );
        let links: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)?;
        let mut addresses = links
            .iter()
            .filter_map(|link| link["addr_info"].as_array())
            .flatten()
            .filter_map(|address| address["local"].as_str()?.parse::<Ipv4Addr>().ok());
        let address = addresses
            .next()
            .context("worker network has no IPv4 address")?;
        ensure!(
            addresses.next().is_none(),
            "worker network has multiple IPv4 addresses"
        );
        Ok(address)
    }

    pub(crate) async fn prepare_worker_network(
        &self,
        target: &Target,
        management_mac: &str,
        data_mac: &str,
        data_ip: Ipv4Addr,
    ) -> Result<()> {
        ensure!(
            [management_mac, data_mac].iter().all(|mac| mac.len() == 17
                && mac.split(':').all(|octet| octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit()))),
            "invalid worker network identity"
        );
        let input = format!("{management_mac}\n{}\n{data_mac}\n{data_ip}\n", target.ip);
        let script = worker_script(include_str!("guest_worker_network.sh"));
        self.worker_bootstrap(target, &script, input.as_bytes(), 20)
            .await
            .context("worker network does not yet match the reserved interfaces")
    }

    pub(crate) async fn check_worker_management_routes(
        &self,
        target: &Target,
        api_host: &str,
        peers: &std::collections::BTreeSet<Ipv4Addr>,
    ) -> Result<()> {
        let mut input = std::iter::once(api_host.to_owned())
            .chain(std::iter::once(target.ip.to_string()))
            .chain(peers.iter().map(ToString::to_string))
            .collect::<Vec<_>>()
            .join("\n");
        input.push('\n');
        self.worker_bootstrap(
            target,
            r#"set -eu
                IFS= read -r host
                IFS= read -r management_ip
                defaults=$(ip -o -4 route show default)
                printf '%s\n' "$defaults" | awk '
                    NF {
                        for (i=1; i<NF; i++) if ($i=="dev" && $(i+1)=="data0") next
                        exit 1
                    }'
                resolved=$(getent ahostsv4 "$host")
                addresses=$(printf '%s\n' "$resolved" | awk '{print $1}' | sort -u)
                test -n "$addresses"
                peers=$(cat)
                for address in $addresses $peers; do
                    route=$(ip -o -4 route get "$address")
                    printf '%s\n' "$route" | awk -v management_ip="$management_ip" '
                        {
                            for (i=1; i<NF; i++) {
                                if ($i=="dev" && $(i+1)=="management0") device=1
                                if ($i=="src" && $(i+1)==management_ip) source=1
                            }
                        }
                        END { exit !(device && source) }'
                done"#,
            input.as_bytes(),
            15,
        )
        .await
        .context("VKS API and Node addresses must use management0. Configure management routes for remote addresses.")
    }

    pub(crate) async fn worker_tailnet_ip(&self, target: &Target) -> Result<Option<Ipv4Addr>> {
        let (_session, mut command) = self.guest_command(target, false).await?;
        let output = timeout(
            Duration::from_secs(12),
            command
                .arg("command -v tailscale >/dev/null && { tailscale ip -4 2>/dev/null || true; }")
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(
            output.status.success(),
            "could not query the guest tailnet client"
        );
        let value = std::str::from_utf8(&output.stdout)?.trim();
        if value.is_empty() {
            return Ok(None);
        }
        let ip: Ipv4Addr = value
            .parse()
            .context("invalid guest tailnet IPv4 address")?;
        ensure!(
            Ipv4Addr::new(100, 64, 0, 0) <= ip && ip <= Ipv4Addr::new(100, 127, 255, 255),
            "guest tailnet address is outside 100.64.0.0/10"
        );
        Ok(Some(ip))
    }

    pub(crate) async fn enroll_worker_tailnet(
        &self,
        target: &Target,
        name: &str,
        server: &str,
        key: &str,
    ) -> Result<()> {
        ensure!(
            vmotter_edge::valid_hostname(name) && !name.contains('.'),
            "invalid tailnet worker name"
        );
        self.worker_bootstrap(
            target,
            r#"sudo -n flock -w 5 /run/vmotter-tailnet.lock /bin/sh -c '
                set -eu
                if tailscale ip -4 >/dev/null 2>&1; then exit 0; fi
                IFS= read -r server
                IFS= read -r name
                umask 077
                f=$(mktemp /run/vmotter-tailnet.XXXXXX)
                trap "rm -f -- $f" EXIT
                cat > "$f"
                systemctl enable --now tailscaled.service
                timeout 65s tailscale up --timeout=55s --login-server="$server" --hostname="$name" --auth-key="file:$f" --accept-dns=false --accept-routes=false
            '"#,
            format!("{server}\n{name}\n{key}\n").as_bytes(),
            75,
        )
        .await
        .context("enroll worker in the tailnet")
    }

    pub(crate) async fn configure_worker_boot(
        &self,
        target: &Target,
        registered: bool,
    ) -> Result<()> {
        match self.worker_bootstrap(
            target,
            r#"sudo -n flock -w 5 /run/vmotter-worker-boot.lock /bin/sh -c '
                set -eu
                read -r registered
                command -v crictl >/dev/null 2>&1 || exit 79
                # OpenYurt parses crictl output as JSON. An explicit endpoint
                # suppresses the default endpoint discovery warnings.
                if ! test -e /etc/crictl.yaml && ! test -L /etc/crictl.yaml; then
                    (
                        f=$(mktemp /etc/.vmotter-crictl.XXXXXX)
                        trap "rm -f -- $f" EXIT
                        printf "runtime-endpoint: unix:///run/containerd/containerd.sock\nimage-endpoint: unix:///run/containerd/containerd.sock\n" > "$f"
                        chmod 0644 "$f"
                        ln -- "$f" /etc/crictl.yaml
                    )
                fi
                if test "$registered" = no; then
                    containers=$(crictl --runtime-endpoint unix:///run/containerd/containerd.sock ps --state Running -o json 2>&1) || exit 80
                    case "$containers" in
                        "{"*) ;;
                        *) exit 80 ;;
                    esac
                fi
                dir=/etc/systemd/system/kubelet.service.d
                file=$dir/90-vmotter-yurthub.conf
                if ! printf "[Unit]\nWants=yurthub.service\n" | cmp -s - "$file"; then
                    install -d -m 0755 "$dir"
                    f=$(mktemp "$dir/.vmotter-yurthub.XXXXXX")
                    trap "rm -f -- $f" EXIT
                    printf "[Unit]\nWants=yurthub.service\n" > "$f"
                    chmod 0644 "$f"
                    mv -f -- "$f" "$file"
                    systemctl daemon-reload
                fi
                if test "$(systemctl show -p LoadState --value yurthub.service)" = loaded; then
                    systemctl start yurthub.service
                fi
                if test "$registered" = yes && test -s /etc/kubernetes/kubelet.conf; then
                    systemctl enable --now kubelet.service
                fi
            '"#,
            if registered { b"yes\n" } else { b"no\n" },
            25,
        )
        .await
        {
            Err(error)
                if error.downcast_ref::<GuestBootstrapExit>()
                    .is_some_and(|status| status.0.code() == Some(79)) =>
            {
                anyhow::bail!("The VKS worker image is missing crictl. Install cri-tools in the worker image.")
            }
            Err(error)
                if error.downcast_ref::<GuestBootstrapExit>()
                    .is_some_and(|status| status.0.code() == Some(80)) =>
            {
                anyhow::bail!("crictl could not provide clean container JSON. Check the worker runtime and cri-tools compatibility with OpenYurt.")
            }
            result => result.context("configure Kubernetes worker services for restart"),
        }
    }

    pub(crate) async fn join_worker(
        &self,
        target: &Target,
        name: &str,
        ca_sha256: &str,
        config: &[u8],
    ) -> Result<()> {
        ensure!(
            vmotter_edge::valid_hostname(name)
                && !name.contains('.')
                && ca_sha256.len() == 64
                && ca_sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid worker bootstrap identity"
        );
        let script = worker_script(include_str!("guest_worker_join.sh"));
        let mut input = format!("{name}\n{}\n{}\n", target.id, ca_sha256.to_ascii_lowercase())
            .into_bytes();
        input.extend_from_slice(config);
        match self.worker_bootstrap(target, &script, &input, 170).await {
            Err(error)
                if error.downcast_ref::<GuestBootstrapExit>()
                    .is_some_and(|status| status.0.code() == Some(78)) =>
            {
                anyhow::bail!(WORKER_BOOTSTRAP_CONFLICT)
            }
            result => result.context("join worker to Kubernetes"),
        }
    }

    async fn worker_bootstrap(
        &self,
        target: &Target,
        script: &str,
        input: &[u8],
        seconds: u64,
    ) -> Result<()> {
        let (_session, mut command) = self.guest_command(target, false).await?;
        // Keep credentials off the remote command line and out of logs.
        let mut child = spawn_guest_stdin(&mut command, script).context("start guest bootstrap")?;
        let mut stdin = child
            .stdin
            .take()
            .context("open Kubernetes bootstrap input")?;
        timeout(Duration::from_secs(seconds), async {
            let sent = stdin.write_all(input).await;
            drop(stdin);
            let status = child.wait().await?;
            if !status.success() {
                return Err(GuestBootstrapExit(status).into());
            }
            if let Err(error) = sent {
                ensure!(
                    error.kind() == std::io::ErrorKind::BrokenPipe,
                    "send guest bootstrap input: {error}"
                );
            }
            Ok(())
        })
        .await
        .context("guest bootstrap command timed out")?
    }

    pub(crate) async fn issue_one_time_password(&self, target: &Target) -> Result<String> {
        let password = Uuid::new_v4().simple().to_string();
        let body = include_str!("guest_password.sh");
        // Shell arguments are fixed account identifiers. The credential only travels on stdin.
        let script = format!(
            "sudo -n flock -w 5 /run/vmotter-login.lock sh -ec '{}' -- '{}' '{}'",
            body.replace('\'', "'\"'\"'"),
            PASSWORD_USER,
            PASSWORD_ACCOUNT_DESCRIPTION,
        );
        self.worker_bootstrap(target, &script, format!("{password}\n").as_bytes(), 25)
            .await
            .context("issue one-time SSH password")?;
        Ok(password)
    }

    pub(crate) async fn set_login(&self, target: &Target, password: Option<&str>) -> Result<()> {
        // The controller uses a CA-signed key even when device keys are disabled.
        let settings = if password.is_some() {
            "PasswordAuthentication yes\nAuthorizedKeysFile none"
        } else {
            "PasswordAuthentication no\nAuthorizedKeysFile .ssh/authorized_keys"
        };
        let script = format!(
            r##"sudo -n flock /run/vmotter-login.lock sh -ec '
            file=/etc/ssh/sshd_config
            temp=$(mktemp)
            cp "$file" "$temp"
            sed "/^# BEGIN VMotter login$/,/^# END VMotter login$/d" "$temp" > "$file"
            printf "\n%s\n" "# BEGIN VMotter login
Match User ubuntu
{settings}
# END VMotter login" >> "$file"
            if ! /usr/sbin/sshd -t || ! {} || ! systemctl reload ssh.service; then
                cp "$temp" "$file"
                rm -f "$temp"
                exit 1
            fi
            rm -f "$temp"
            if test "{}" = yes; then
                account=$(getent passwd "{}" || true)
                if test "$(printf "%s" "$account" | cut -d: -f5)" = "{}"; then
                    chage -E 1 "{}"
                fi
            fi
        '"##,
            if password.is_some() {
                "chpasswd"
            } else {
                "true"
            },
            if password.is_none() { "yes" } else { "no" },
            PASSWORD_USER,
            PASSWORD_ACCOUNT_DESCRIPTION,
            PASSWORD_USER,
        );
        let input = password
            .map(|value| format!("ubuntu:{value}\n"))
            .unwrap_or_default();
        self.worker_bootstrap(target, &script, input.as_bytes(), 20)
            .await
    }

    pub(crate) async fn apply_device_keys(
        &self,
        target: Target,
        generation: i64,
        public_keys: &[String],
    ) -> Result<()> {
        let script = vmotter_worker::device_keys_script(generation, public_keys)?;
        let (_session, mut command) = self.guest_command(&target, false).await?;
        let mut child = spawn_guest_stdin(&mut command, "sh -s").context("start SSH key synchronization")?;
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
        let mut heartbeat = interval(SESSION_HEARTBEAT);
        let lifetime = sleep(SESSION_LIFETIME);
        tokio::pin!(lifetime);
        loop {
            tokio::select! {
                received = socket.recv() => {
                    if !auth.check_session(&headers).await.unwrap_or(false) { break; }
                    match received {
                        Some(Ok(Message::Binary(data))) => timeout(SESSION_IO_TIMEOUT, stdin.write_all(&data)).await??,
                        Some(Ok(Message::Text(data))) => timeout(SESSION_IO_TIMEOUT, stdin.write_all(data.as_bytes())).await??,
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
                        timeout(SESSION_IO_TIMEOUT, socket.send(Message::Text("ready".into()))).await??;
                        ready = true;
                    }
                    timeout(SESSION_IO_TIMEOUT, socket.send(Message::Binary(output[..size].to_vec().into()))).await??;
                }
                size = stderr.read(&mut diagnostic), if stderr_open => {
                    let size = size?;
                    stderr_open = size != 0;
                    if stderr_open {
                        timeout(SESSION_IO_TIMEOUT, socket.send(Message::Binary(diagnostic[..size].to_vec().into()))).await??;
                    }
                }
                _ = heartbeat.tick() => {
                    if !session_ping(socket, &auth, &headers).await? { break; }
                }
                _ = &mut lifetime => break,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn managed_worker_repairs_only_the_seeded_data_device() -> Result<()> {
    use std::process::Command;
    let root = tempfile::tempdir()?;
    let write = |path: &str, value: &str| -> Result<()> {
        let file = root.path().join(path);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, value)?;
        Ok(())
    };
    write("sys/class/net/management0/address", "0a:11:22:33:44:55")?;
    write("sys/class/net/ens2/address", "02:11:22:33:44:55")?;
    write("sys/class/net/ens2/mtu", "1500")?;
    write("run/cloud-init/result.json", "{}")?;
    write(
        "run/systemd/network/10-netplan-data.network",
        "PermanentMACAddress=02:11:22:33:44:55\nName=data0\nMTUBytes=1450\n",
    )?;
    let script = include_str!("guest_worker_network.sh")
        .replace("/sys/", "./sys/")
        .replace("/run/", "./run/")
        .replace("/etc/", "./etc/");
    let run = |data_mac: &str, data_address: &str| -> Result<bool> {
        let mock = r#"
            ip() {
                case "$*" in
                    '-o -4 address show dev management0 scope global') echo '1: management0 inet 10.1.0.4/24' ;;
                    '-o -4 address show dev ens2 scope global'|'-o -4 address show dev data0 scope global') echo '2: data inet 10.2.0.4/24' ;;
                    'link set dev ens2 down') touch changed ;;
                    'link set dev ens2 name data0 mtu 1450') mv sys/class/net/ens2 sys/class/net/data0 ;;
                    'link set dev data0 up') : ;;
                    *) exit 2 ;;
                esac
            }
            networkctl() {
                test "$*" = 'reconfigure data0'
                echo 1450 > sys/class/net/data0/mtu
            }
        "#;
        let input = format!("0a:11:22:33:44:55\n10.1.0.4\n{data_mac}\n{data_address}\n");
        Ok(Command::new("sh")
            .current_dir(root.path())
            .args(["-c", &format!("{mock}\n(\n{script}\n) <<'INPUT'\n{input}INPUT")])
            .status()?
            .success())
    };
    let mac = "02:11:22:33:44:55";
    assert!(!run("02:aa:bb:cc:dd:ee", "10.2.0.4")?);
    assert!(!run(mac, "10.2.0.9")?);
    write("etc/kubernetes/kubelet.conf", "occupied")?;
    assert!(!run(mac, "10.2.0.4")?);
    assert!(!root.path().join("changed").exists());
    fs::remove_file(root.path().join("etc/kubernetes/kubelet.conf"))?;
    assert!(run(mac, "10.2.0.4")?);
    assert!(root.path().join("changed").exists());
    assert!(run(mac, "10.2.0.4")?);
    Ok(())
}
