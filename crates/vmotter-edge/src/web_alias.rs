use super::{Config, Policy, WebAliasRoute, read_config, valid_hostname};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown},
    os::unix::net::UnixStream,
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy_bidirectional},
    net::{TcpListener, TcpStream, UnixListener},
    sync::{Semaphore, watch},
    time::timeout,
};

pub(super) const PROXY_PORT: u16 = 18443;
pub(super) const LEGACY_PORT: u16 = 18444;
const CONTROL: &str = "/run/vmotter-edge-web/control.sock";
const HANDSHAKE: Duration = Duration::from_secs(5);
const MAX_POLICY: u64 = 4 * 1024 * 1024;
#[derive(Default)]
struct Pool {
    targets: Vec<WebAliasRoute>,
    cursor: std::sync::atomic::AtomicUsize,
}

type Routes = HashMap<String, Pool>;

type Binding = (uuid::Uuid, i64, i64, uuid::Uuid, uuid::Uuid, uuid::Uuid);
type Sessions = Arc<Mutex<Vec<Weak<Session>>>>;

struct Session {
    host: String,
    target: std::net::SocketAddrV4,
    binding: Binding,
}

fn binding(route: &WebAliasRoute) -> Binding {
    (
        route.route_uid,
        route.cluster_generation,
        route.route_generation,
        route.port_id,
        route.vm_id,
        route.node_uid,
    )
}

pub(super) fn listener_policy(policy: &Policy) -> Policy {
    Policy {
        web_aliases: policy.web_aliases.clone(),
        ..Policy::default()
    }
    .with_subnets_from(policy)
}

pub(super) fn publish(config: &Config, policy: &Policy) -> Result<()> {
    if !config.web_aliases {
        return Ok(());
    }
    let aliases = listener_policy(policy);
    let mut socket = UnixStream::connect(CONTROL)?;
    socket.set_write_timeout(Some(HANDSHAKE))?;
    socket.set_read_timeout(Some(HANDSHAKE))?;
    socket.write_all(&serde_json::to_vec(&aliases)?)?;
    socket.shutdown(Shutdown::Write)?;
    let mut ack = [0; 2];
    socket.read_exact(&mut ack)?;
    ensure!(&ack == b"OK", "web alias router rejected policy");
    Ok(())
}

pub fn serve_web_alias(path: &Path) -> Result<()> {
    let config = read_config(path)?;
    if !config.web_aliases {
        return Ok(());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(config))
}

async fn run(config: Config) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PROXY_PORT)).await?;
    let path = Path::new(CONTROL);
    if path.try_exists()? {
        ensure!(
            UnixStream::connect(path).is_err(),
            "another web alias router is active"
        );
        std::fs::remove_file(path)?;
    }
    let control = UnixListener::bind(path)?;
    let (routes, _) = watch::channel(Routes::new());
    let capacity = Arc::new(Semaphore::new(1024));
    let sessions: Sessions = Default::default();
    loop {
        tokio::select! {
            update = control.accept() => {
                let (mut socket, _) = update?;
                let result = timeout(HANDSHAKE, async {
                    let mut bytes = Vec::new();
                    (&mut socket).take(MAX_POLICY + 1).read_to_end(&mut bytes).await?;
                    ensure!(bytes.len() as u64 <= MAX_POLICY, "oversize alias policy");
                    let policy: Policy = serde_json::from_slice(&bytes)?;
                    policy.validate(&config)?;
                    let next = pools(policy.web_aliases);
                    let withdrawn: Vec<_> = {
                        let mut entries = sessions.lock().expect("web alias sessions");
                        entries.retain(|entry| entry.strong_count()>0);
                        entries.iter().filter(|entry| entry.upgrade().is_some_and(|session| {
                            resolve(&next,&session.host,Some((session.target,session.binding)),&[]).is_err()
                        })).cloned().collect()
                    };
                    routes.send_replace(next);
                    while withdrawn.iter().any(|entry| entry.strong_count()>0) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    socket.write_all(b"OK").await?;
                    Ok::<_, anyhow::Error>(())
                }).await;
                if !matches!(result, Ok(Ok(()))) {
                    eprintln!("Web alias policy update failed: {result:?}");
                }
            }
            incoming = listener.accept() => {
                let (client, _) = incoming?;
                let Ok(permit) = capacity.clone().try_acquire_owned() else { continue };
                let current = routes.subscribe();
                let sessions = sessions.clone();
                let fallback = config.external_https_fallback;
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = forward(client, current, sessions, fallback).await;
                });
            }
        }
    }
}

async fn read_hello(client: &mut BufReader<TcpStream>) -> Result<(String, Vec<u8>)> {
    let mut source = Vec::new();
    client.take(108).read_until(b'\n', &mut source).await?;
    ensure!(
        source.starts_with(b"PROXY ") && source.ends_with(b"\r\n"),
        "missing Edge PROXY header"
    );
    let mut bytes = Vec::new();
    let mut acceptor = rustls::server::Acceptor::default();
    loop {
        let mut header = [0; 5];
        client.read_exact(&mut header).await?;
        let size = usize::from(u16::from_be_bytes([header[3], header[4]]));
        ensure!(
            size <= 16384 && bytes.len() + 5 + size <= 65536,
            "oversize TLS ClientHello"
        );
        let at = bytes.len();
        bytes.extend(header);
        bytes.resize(at + 5 + size, 0);
        client.read_exact(&mut bytes[at + 5..]).await?;
        acceptor.read_tls(&mut &bytes[at..])?;
        if let Some(accepted) = acceptor.accept().map_err(|(error, _)| error)? {
            let hello = accepted.client_hello();
            let name = hello
                .server_name()
                .context("missing TLS server name")?
                .to_ascii_lowercase();
            ensure!(valid_hostname(&name), "invalid TLS server name");
            return Ok((name, bytes));
        }
    }
}

fn pools(routes: impl IntoIterator<Item = WebAliasRoute>) -> Routes {
    let mut pools = Routes::new();
    for route in routes {
        pools
            .entry(route.hostname.clone())
            .or_default()
            .targets
            .push(route);
    }
    pools
}

fn resolve<'a>(
    routes: &'a Routes,
    host: &str,
    pinned: Option<(std::net::SocketAddrV4, Binding)>,
    attempted: &[std::net::SocketAddrV4],
) -> Result<(&'a WebAliasRoute, Duration)> {
    let pool = routes.get(host).context("unknown web alias")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let index = if pinned.is_some() {
        0
    } else {
        pool.cursor
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    };
    let route = (0..pool.targets.len())
        .map(|offset| &pool.targets[index.wrapping_add(offset) % pool.targets.len()])
        .find(|route| {
            route.validity.from <= now.as_secs()
                && now.as_secs() < route.validity.until
                && !attempted.contains(&route.target)
                && pinned.is_none_or(|identity| identity == (route.target, binding(route)))
        })
        .context("no active web alias target")?;
    Ok((route, Duration::from_secs(route.validity.until) - now))
}

async fn forward(
    client: TcpStream,
    mut routes: watch::Receiver<Routes>,
    sessions: Sessions,
    fallback: Option<std::net::SocketAddrV4>,
) -> Result<()> {
    let mut client = BufReader::new(client);
    let (host, hello) = timeout(HANDSHAKE, read_hello(&mut client)).await??;
    let known = routes.borrow().contains_key(&host);
    if !known && let Some(target) = fallback {
        let mut upstream = timeout(HANDSHAKE, TcpStream::connect(target)).await??;
        upstream.write_all(&hello).await?;
        copy_bidirectional(&mut client, &mut upstream).await?;
        return Ok(());
    }
    let mut attempted = Vec::new();
    let deadline = tokio::time::Instant::now() + HANDSHAKE;
    let (session, mut upstream) = loop {
        let (target, identity, remaining) = {
            let current = routes.borrow_and_update();
            let (route, remaining) = resolve(&current, &host, None, &attempted)?;
            (route.target, binding(route), remaining)
        };
        let session = Arc::new(Session {
            host: host.clone(),
            target,
            binding: identity,
        });
        {
            let mut entries = sessions.lock().expect("web alias sessions");
            entries.retain(|entry| entry.strong_count() > 0);
            entries.push(Arc::downgrade(&session));
        }
        attempted.push(target);
        let budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        ensure!(!budget.is_zero(), "web alias connection deadline elapsed");
        let connect = timeout(
            Duration::from_millis(750).min(budget).min(remaining),
            TcpStream::connect(target),
        );
        tokio::pin!(connect);
        let connection = loop {
            tokio::select! {
                biased;
                update = routes.changed() => {
                    update?;
                    if resolve(&routes.borrow(),&host,Some((target,identity)),&[]).is_err() {
                        break None;
                    }
                }
                result = &mut connect => break result.ok().and_then(Result::ok),
            }
        };
        if let Some(upstream) = connection {
            break (session, upstream);
        }
    };
    let transfer = async {
        upstream.write_all(&hello).await?;
        copy_bidirectional(&mut client, &mut upstream).await
    };
    tokio::pin!(transfer);
    loop {
        let remaining = {
            let current = routes.borrow_and_update();
            let (_, remaining) = resolve(
                &current,
                &host,
                Some((session.target, session.binding)),
                &[],
            )?;
            remaining
        };
        tokio::select! {
            biased;
            update = routes.changed() => update?,
            _ = tokio::time::sleep(remaining) => return Ok(()),
            result = &mut transfer => { result?; return Ok(()) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(hostname: &str, target: std::net::SocketAddrV4) -> WebAliasRoute {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        WebAliasRoute {
            hostname: hostname.into(),
            target,
            route_uid: uuid::Uuid::new_v4(),
            cluster_generation: 1,
            route_generation: 1,
            port_id: uuid::Uuid::new_v4(),
            vm_id: uuid::Uuid::new_v4(),
            node_uid: uuid::Uuid::new_v4(),
            validity: crate::RouteValidity {
                from: now,
                until: now + 30,
            },
        }
    }

    fn hello(host: &'static str) -> Vec<u8> {
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        let mut client =
            rustls::ClientConnection::new(Arc::new(config), host.try_into().unwrap()).unwrap();
        let mut bytes = Vec::new();
        client.write_tls(&mut bytes).unwrap();
        bytes
    }

    async fn client(
        listener: &TcpListener,
        table: &watch::Sender<Routes>,
        host: &'static str,
    ) -> (TcpStream, Vec<u8>, tokio::task::JoinHandle<Result<()>>) {
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let task = tokio::spawn(forward(peer, table.subscribe(), Default::default(), None));
        let tls = hello(host);
        client
            .write_all(b"PROXY TCP4 192.0.2.1 192.0.2.2 10000 443\r\n")
            .await
            .unwrap();
        client.write_all(&tls).await.unwrap();
        (client, tls, task)
    }

    #[tokio::test]
    async fn withdrawal_closes_only_the_matching_tls_session() -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let std::net::SocketAddr::V4(target) = backend.local_addr()? else {
            unreachable!()
        };
        let (table, _) = watch::channel(pools(
            ["one.example.org", "two.example.org"]
                .into_iter()
                .map(|host| route(host, target)),
        ));
        let (mut one, hello_one, first) = client(&listener, &table, "one.example.org").await;
        let (mut one_backend, _) = timeout(HANDSHAKE, backend.accept()).await??;
        let mut actual = vec![0; hello_one.len()];
        one_backend.read_exact(&mut actual).await?;
        assert_eq!(hello_one, actual);
        let (mut two, hello_two, second) = client(&listener, &table, "two.example.org").await;
        let (mut two_backend, _) = timeout(HANDSHAKE, backend.accept()).await??;
        let mut actual = vec![0; hello_two.len()];
        two_backend.read_exact(&mut actual).await?;
        assert_eq!(hello_two, actual);
        table.send_modify(|routes| {
            routes.remove("one.example.org");
        });
        assert!(timeout(HANDSHAKE, first).await??.is_err());
        let mut byte = [0];
        assert_eq!(timeout(HANDSHAKE, one.read(&mut byte)).await??, 0);
        two_backend.write_all(b"x").await?;
        timeout(HANDSHAKE, two.read_exact(&mut byte)).await??;
        assert_eq!(byte, *b"x");
        second.abort();
        Ok(())
    }
    #[tokio::test]
    async fn same_hostname_balances_workers_and_preserves_the_remaining_session() -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let first_backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let second_backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let std::net::SocketAddr::V4(first_target) = first_backend.local_addr()? else {
            unreachable!()
        };
        let std::net::SocketAddr::V4(second_target) = second_backend.local_addr()? else {
            unreachable!()
        };
        let host = "workers.example.org";
        let first_route = route(host, first_target);
        let mut second_route = route(host, second_target);
        second_route.route_uid = first_route.route_uid;
        let (table, _) = watch::channel(pools([first_route, second_route]));
        let (mut first, first_hello, first_task) = client(&listener, &table, host).await;
        let (mut upstream_a, _) = timeout(HANDSHAKE, first_backend.accept()).await??;
        let mut received = vec![0; first_hello.len()];
        upstream_a.read_exact(&mut received).await?;
        assert_eq!(received, first_hello);
        let (mut second, second_hello, second_task) = client(&listener, &table, host).await;
        let (mut upstream_b, _) = timeout(HANDSHAKE, second_backend.accept()).await??;
        let mut received = vec![0; second_hello.len()];
        upstream_b.read_exact(&mut received).await?;
        assert_eq!(received, second_hello);

        // A stale entry may still be live while its TCP endpoint is gone.
        // A new client must reach the healthy worker before sending TLS bytes.
        drop(first_backend);
        let (third, third_hello, third_task) = client(&listener, &table, host).await;
        let (mut upstream_c, _) = timeout(HANDSHAKE, second_backend.accept()).await??;
        let mut received = vec![0; third_hello.len()];
        upstream_c.read_exact(&mut received).await?;
        assert_eq!(received, third_hello);
        table.send_modify(|routes| {
            routes
                .get_mut(host)
                .unwrap()
                .targets
                .retain(|r| r.target == second_target)
        });
        assert!(timeout(HANDSHAKE, first_task).await??.is_err());
        let mut byte = [0];
        assert_eq!(timeout(HANDSHAKE, first.read(&mut byte)).await??, 0);
        upstream_b.write_all(b"x").await?;
        timeout(HANDSHAKE, second.read_exact(&mut byte)).await??;
        assert_eq!(byte, *b"x");
        drop(third);
        second_task.abort();
        third_task.abort();
        Ok(())
    }
}
