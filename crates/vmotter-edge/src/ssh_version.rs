use super::{Config, Policy, SshTlsRoute, read_config, valid_hostname};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{Shutdown, SocketAddrV4},
    os::unix::net::UnixStream,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy_bidirectional},
    net::{TcpListener, TcpStream, UnixListener},
    sync::{Semaphore, watch},
    time::timeout,
};

type Routes = HashMap<String, SshTlsRoute>;
const CONTROL: &str = "/run/vmotter-edge-ssh/control.sock";
const HANDSHAKE: Duration = Duration::from_secs(5);
const MAX_POLICY: u64 = 4 * 1024 * 1024;

// Acknowledge the actual in-memory table, including an empty withdrawal.
// The socket lives in a private runtime directory owned by the service.
pub(super) fn publish(config: &Config, policy: &Policy) -> Result<()> {
    let Some(listen) = config.ssh_version_listen else {
        return Ok(());
    };
    let ssh_policy = Policy {
        ssh_tls: policy.ssh_tls.clone(),
        target_subnets: policy.ssh_tls.iter().filter_map(|route| {
            policy.target_subnets.get(&route.target).map(|subnet| (route.target, *subnet))
        }).collect(),
        ..Policy::default()
    };
    let mut socket = UnixStream::connect(CONTROL)?;
    socket.set_write_timeout(Some(HANDSHAKE))?;
    socket.set_read_timeout(Some(HANDSHAKE))?;
    socket.write_all(&serde_json::to_vec(&(listen, ssh_policy))?)?;
    socket.shutdown(Shutdown::Write)?;
    let mut ack = [0; 2];
    socket.read_exact(&mut ack)?;
    ensure!(&ack == b"OK", "SSH listener rejected policy");
    Ok(())
}

pub fn serve_ssh(path: &Path) -> Result<()> {
    let config = read_config(path)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(config))
}

async fn run(config: Config) -> Result<()> {
    let bind = config
        .ssh_version_listen
        .context("missing ssh_version_listen")?;
    let listener = TcpListener::bind(bind).await?;
    let path = Path::new(CONTROL);
    if path.try_exists()? {
        ensure!(
            UnixStream::connect(path).is_err(),
            "another SSH router is active"
        );
        std::fs::remove_file(path)?;
    }
    let control = UnixListener::bind(path)?;
    let (routes, _) = watch::channel(Routes::new());
    let capacity = Arc::new(Semaphore::new(512));
    loop {
        tokio::select! {
            biased;
            update = control.accept() => {
                let (mut socket, _) = update?;
                let mut bytes = Vec::new();
                let result = timeout(HANDSHAKE, async {
                    AsyncReadExt::take(&mut socket, MAX_POLICY + 1).read_to_end(&mut bytes).await?;
                    ensure!(bytes.len() as u64 <= MAX_POLICY, "oversize SSH policy");
                    let (address, policy): (SocketAddrV4, Policy) = serde_json::from_slice(&bytes)?;
                    ensure!(address == bind, "SSH listener mismatch");
                    policy.validate(&config)?;
                    routes.send_replace(policy.ssh_tls.into_iter()
                        .map(|route| (route.hostname.clone(), route)).collect());
                    socket.write_all(b"OK").await?;
                    Ok::<_, anyhow::Error>(())
                }).await;
                if !matches!(result, Ok(Ok(()))) {
                    eprintln!("SSH policy update failed: {result:?}");
                }
            }
            incoming = listener.accept() => {
                let (client, _) = incoming?;
                let Ok(permit) = capacity.clone().try_acquire_owned() else { continue };
                let current = routes.subscribe();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = forward(client, current).await;
                });
            }
        }
    }
}

fn destination(line: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(line).ok()?.strip_suffix("\r\n")?;
    let (software, host) = line.strip_prefix("SSH-2.0-")?.rsplit_once(' ')?;
    if software.is_empty() || !software.bytes().all(|b| b == b' ' || b.is_ascii_graphic()) {
        return None;
    }
    valid_hostname(host).then_some(host)
}

fn resolve(routes: &Routes, host: &str) -> Result<(SocketAddrV4, Duration)> {
    let route = routes.get(host).context("unknown SSH host")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    ensure!(
        route.validity.from <= now.as_secs() && now.as_secs() < route.validity.until,
        "inactive route"
    );
    Ok((
        route.target,
        Duration::from_secs(route.validity.until) - now,
    ))
}

async fn forward(client: TcpStream, mut routes: watch::Receiver<Routes>) -> Result<()> {
    // Keep pipelined key exchange bytes and relay the exact identification
    // string. Both endpoints include it in the SSH exchange hash.
    let mut client = BufReader::new(client);
    let mut line = Vec::with_capacity(255);
    timeout(
        HANDSHAKE,
        (&mut client).take(255).read_until(b'\n', &mut line),
    )
    .await??;
    let host = destination(&line).context("missing public SSH hostname")?;
    let (target, lifetime) = resolve(&routes.borrow(), host)?;
    let mut guest = timeout(HANDSHAKE.min(lifetime), TcpStream::connect(target)).await??;
    ensure!(
        resolve(&routes.borrow(), host)?.0 == target,
        "route changed"
    );
    guest.write_all(&line).await?;
    let transfer = copy_bidirectional(&mut client, &mut guest);
    tokio::pin!(transfer);
    loop {
        let (current, remaining) = resolve(&routes.borrow_and_update(), host)?;
        ensure!(target == current, "guest address changed");
        tokio::select! {
            result = &mut transfer => { result?; return Ok(()); }
            changed = routes.changed() => changed?,
            _ = tokio::time::sleep(remaining) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_an_exact_hostname_in_the_client_comment() {
        assert_eq!(
            destination(b"SSH-2.0-OpenSSH_10.3 abc.example.org\r\n"),
            Some("abc.example.org")
        );
        assert_eq!(
            destination(b"SSH-2.0-OpenSSH_10.2 Ubuntu-1 abc.example.org\r\n"),
            Some("abc.example.org")
        );
        for line in [
            "SSH-2.0-OpenSSH_10.3\r\n",
            "SSH-2.0-X a.org\n",
            "SSH-2.0-X a.org:22\r\n",
            "SSH-2.0-X a.org\0b.org\r\n",
            "SSH-1.5-X a.org\r\n",
        ] {
            assert!(destination(line.as_bytes()).is_none());
        }
    }

    #[test]
    fn shared_port_is_exclusive_and_only_live_targets_are_accepted() -> Result<()> {
        let mut config = crate::tests::config();
        config.ssh_version_listen = Some("192.0.2.21:22".parse()?);
        config.validate()?;
        let mut policy = Policy::default();
        let target = "10.72.0.17:22".parse()?;
        policy.ssh_tls.push(SshTlsRoute {
            hostname: "a.example.net".into(),
            target,
            validity: crate::RouteValidity { from: 1, until: 61 },
        });
        policy.validate(&config)?;
        policy.tcp.push(crate::TcpRoute {
            public: "192.0.2.21:22".parse()?,
            target,
        });
        assert!(policy.validate(&config).is_err());
        let expired = HashMap::from([("a.example.net".into(), policy.ssh_tls.remove(0))]);
        assert!(resolve(&expired, "a.example.net").is_err());
        config.ssh_ports = Some([22, 99]);
        assert!(config.validate().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn preserves_pipelined_data_and_drops_withdrawn_sessions() -> Result<()> {
        let guest = TcpListener::bind("127.0.0.1:0").await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let std::net::SocketAddr::V4(target) = guest.local_addr()? else {
            unreachable!()
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let hostname = "vm.example.org".to_owned();
        let route = SshTlsRoute {
            hostname: hostname.clone(),
            target,
            validity: crate::RouteValidity {
                from: now,
                until: now + 60,
            },
        };
        let (updates, routes) = watch::channel(HashMap::from([(hostname, route)]));
        assert!(resolve(&routes.borrow(), "other.example.org").is_err());
        let mut client = TcpStream::connect(listener.local_addr()?).await?;
        let (incoming, _) = listener.accept().await?;
        let task = tokio::spawn(forward(incoming, routes));
        client.write_all(b"SSH-2.0-Open").await?;
        client
            .write_all(b"SSH_10.0 vm.example.org\r\n\0key")
            .await?;
        let (mut server, _) = timeout(HANDSHAKE, guest.accept()).await??;
        let expected = b"SSH-2.0-OpenSSH_10.0 vm.example.org\r\n\0key";
        let mut bytes = [0; 128];
        timeout(HANDSHAKE, server.read_exact(&mut bytes[..expected.len()])).await??;
        assert_eq!(&bytes[..expected.len()], expected);
        server.write_all(b"ok").await?;
        timeout(HANDSHAKE, client.read_exact(&mut bytes[..2])).await??;
        assert_eq!(&bytes[..2], b"ok");
        updates.send_replace(Routes::new());
        assert!(timeout(HANDSHAKE, task).await??.is_err());
        assert_eq!(client.read(&mut bytes).await?, 0);
        Ok(())
    }
}
