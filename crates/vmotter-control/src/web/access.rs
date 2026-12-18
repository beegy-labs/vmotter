use super::*;

#[derive(Deserialize)]
pub(super) struct TerminalSize {
    rows: Option<u16>,
    cols: Option<u16>,
}

pub(super) async fn worker_ssh_session(
    app: &App,
    job: &Job,
    vm: Uuid,
) -> Result<(
    ssh::Target,
    Arc<ssh::Access>,
    tokio::sync::OwnedSemaphorePermit,
)> {
    ensure!(job.worker_group_id.is_some() && job.worker_release_id.is_some(), "not a managed VKS worker");
    let target = owned_ssh_target(app, job.id, job.project_id.clone())
        .await
        .map_err(|(_, message)| anyhow::anyhow!(message))?;
    ensure!(target.id == vm, "managed worker VM identity changed");
    let access = app
        .managed_ssh
        .as_ref()
        .context("managed SSH is not configured")?;
    let permit = access.slots.clone().acquire_owned().await?;
    Ok((target, access.clone(), permit))
}

pub(super) async fn ssh_target(app: &App, id: Uuid) -> Result<ssh::Target, ApiError> {
    owned_ssh_target(app, id, jobs::DEFAULT_PROJECT.to_owned()).await
}

async fn owned_ssh_target(app: &App, id: Uuid, project: String) -> Result<ssh::Target, ApiError> {
    let config = app.config.clone();
    task::spawn_blocking(move || {
        let not_ready = (
            StatusCode::CONFLICT,
            "Managed SSH is not ready for this instance.",
        );
        let job = jobs::get_in_project(id, &project)
            .map_err(internal)?
            .filter(|job| job.monitoring_slot.is_none())
            .ok_or((StatusCode::NOT_FOUND, "Instance not found."))?;
        let result = job
            .result
            .as_ref()
            .filter(|_| job.status == "succeeded" && job.deletion_state.is_none())
            .ok_or(not_ready)?;
        let id = result["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(not_ready)?;
        let host_key = result["ssh_host_key"]
            .as_str()
            .and_then(|key| vmotter_worker::ed25519_key(key).ok())
            .ok_or(not_ready)?;
        let ip = if let Some(mac) = result["management_mac"].as_str() {
            let leases = config.vks_management_leases.as_ref().ok_or(not_ready)?;
            crate::dns::reserved_address(leases, id, mac).map_err(internal)?.ok_or(not_ready)?
        } else if project == jobs::DEFAULT_PROJECT {
            let dns = config.dns.as_ref().ok_or(not_ready)?;
            dns.active_addresses().map_err(internal)?.remove(&id).ok_or(not_ready)?
        } else {
            return Err(not_ready);
        };
        Ok(ssh::Target { id, ip, host_key })
    })
    .await
    .map_err(internal)?
}

pub(super) async fn ssh_access(app: &App, headers: &HeaderMap) -> Result<Arc<ssh::Access>, ApiError> {
    if !auth::same_origin(headers) || !app.auth.check_session(headers).await.map_err(internal)? {
        return Err((StatusCode::FORBIDDEN, "A console session is required."));
    }
    app.managed_ssh
        .clone()
        .ok_or((StatusCode::SERVICE_UNAVAILABLE, "Managed SSH is disabled."))
}

pub(super) fn reserve_ssh_slot(
    access: &ssh::Access,
) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    access
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Too many SSH sessions."))
}

#[derive(Deserialize)]
pub(super) struct GuestAuthentication {
    method: String,
    password: Option<String>,
}

pub(super) async fn set_guest_authentication(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<GuestAuthentication>,
) -> Result<StatusCode, ApiError> {
    let login = match (input.method.as_str(), input.password) {
        ("key", None) => None,
        ("password", Some(password))
            if (12..=128).contains(&password.chars().count())
                && !password.chars().any(char::is_control)
                && !password.contains(':') =>
        {
            Some(password)
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                "Use 12–128 characters without colons or control characters.",
            ));
        }
    };
    let access = app
        .managed_ssh
        .as_ref()
        .ok_or((StatusCode::CONFLICT, "Managed SSH is disabled."))?;
    let target = ssh_target(&app, id).await?;
    let _permit = access
        .slots
        .clone()
        .acquire_owned()
        .await
        .map_err(internal)?;
    access
        .set_login(&target, login.as_deref())
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn issue_guest_password(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let access = ssh_access(&app, &headers).await?;
    let target = ssh_target(&app, id).await?;
    let _permit = reserve_ssh_slot(&access)?;
    let password = access
        .issue_one_time_password(&target)
        .await
        .map_err(internal)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "username": ssh::PASSWORD_USER,
            "password": password,
            "host": target.ip,
        })),
    ))
}

pub(super) async fn list_device_keys(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<device_keys::Settings>, ApiError> {
    task::spawn_blocking(move || device_keys::settings(&project, app.managed_ssh.is_some()))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

pub(super) async fn register_device_key(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(input): Json<device_keys::RegisterRequest>,
) -> Result<StatusCode, ApiError> {
    if app.managed_ssh.is_none() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "Managed SSH is disabled."));
    }
    let name = input.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a device name of 1 to 64 characters.",
        ));
    }
    let public_key = vmotter_worker::device_public_key(&input.public_key).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Use an Ed25519 or RSA public key (2048 to 8192 bits).",
        )
    })?;
    match task::spawn_blocking(move || device_keys::register(&project, &name, &public_key))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        device_keys::RegisterOutcome::Saved => Ok(StatusCode::NO_CONTENT),
        device_keys::RegisterOutcome::Duplicate => {
            Err((StatusCode::CONFLICT, "This SSH key is already registered."))
        }
        device_keys::RegisterOutcome::Full => Err((
            StatusCode::CONFLICT,
            "The device key limit has been reached.",
        )),
    }
}

pub(super) async fn delete_device_key(
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<StatusCode, ApiError> {
    let removed = task::spawn_blocking(move || device_keys::remove(&project, id))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "SSH key not found."))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceCertificateRequest {
    key_id: Uuid,
}

pub(super) async fn ssh_device_certificate(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(input): Json<DeviceCertificateRequest>,
) -> Result<Json<Value>, ApiError> {
    let access = app.managed_ssh.as_ref().ok_or((StatusCode::SERVICE_UNAVAILABLE, "Managed SSH is disabled."))?;
    let _permit = reserve_ssh_slot(access)?;
    let row = task::spawn_blocking(move || {
        crate::storage::connect()?.query_opt(
            "SELECT j.result->>'id', j.result->>'ssh_host_key', k.public_key, host(p.address)
             FROM vmotter.jobs j
             JOIN vmotter.ssh_device_keys k ON k.project_id=j.project_id
             JOIN vmotter.network_ports p ON p.id=j.network_port_id
             JOIN vmotter.subnets s ON s.id=p.subnet_id
             JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
             WHERE j.id=$1 AND k.id=$2 AND j.project_id=$3 AND j.status='succeeded'
               AND j.deletion_state IS NULL AND NOT s.external_dhcp
               AND p.released_at IS NULL AND p.withdrawn_at IS NULL
               AND j.monitoring_slot IS NULL AND j.worker_group_id IS NULL AND j.worker_release_id IS NULL
               AND j.result->>'id' IS NOT NULL AND j.result->>'ssh_host_key' IS NOT NULL",
            &[&id,&input.key_id,&project],
        ).map_err(anyhow::Error::from)
    }).await.map_err(internal)?.map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "SSH key or instance not found."))?;
    let vm_id = row.get::<_, String>(0).parse::<Uuid>().map_err(internal)?;
    let host_key = vmotter_worker::ed25519_key(&row.get::<_, String>(1)).map_err(internal)?;
    let key = vmotter_worker::device_public_key(&row.get::<_, String>(2)).map_err(internal)?;
    let certificate = access.certificate(&key, vm_id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({
        "certificate": certificate,
        "host_key": host_key,
        "vm_id": vm_id,
        "private_ip": row.get::<_, String>(3),
    })))
}

pub(super) async fn sync_device_keys(app: &App) -> Result<()> {
    let access = app
        .managed_ssh
        .as_ref()
        .context("managed SSH is disabled")?;
    let config = app.config.clone();
    let work = task::spawn_blocking(move || {
        let snapshot = device_keys::snapshot()?;
        let pending = device_keys::pending(snapshot.generation)?;
        if pending.is_empty() {
            return Ok::<_, anyhow::Error>(None);
        }
        let addresses = config
            .dns
            .as_ref()
            .context("managed SSH requires private DHCP")?
            .active_addresses()?;
        Ok(Some((snapshot, pending, addresses)))
    })
    .await??;
    let Some((snapshot, pending, addresses)) = work else {
        return Ok(());
    };
    for entry in pending {
        let Ok(_permit) = reserve_ssh_slot(access) else {
            break;
        };
        let mut applied = None;
        if let Some(ip) = addresses.get(&entry.vm) {
            let target = ssh::Target {
                id: entry.vm,
                ip: *ip,
                host_key: entry.host_key,
            };
            match access
                .apply_device_keys(target, snapshot.generation, &snapshot.public_keys)
                .await
            {
                Ok(()) => applied = Some(snapshot.generation),
                Err(error) => eprintln!(
                    "VMOtter could not sync device keys to {}: {error:#}",
                    entry.job
                ),
            }
        }
        task::spawn_blocking(move || device_keys::record_attempt(entry.job, applied)).await??;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SshCertificateRequest {
    public_key: String,
}

pub(super) async fn ssh_certificate(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<SshCertificateRequest>,
) -> Result<Json<Value>, ApiError> {
    let access = ssh_access(&app, &headers).await?;
    let key = vmotter_worker::ed25519_key(&request.public_key).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "An Ed25519 public key is required.",
        )
    })?;
    let _permit = reserve_ssh_slot(&access)?;
    let target = ssh_target(&app, id).await?;
    let certificate = access
        .certificate(&key, target.id)
        .await
        .map_err(internal)?;
    Ok(Json(serde_json::json!({
        "certificate": certificate,
        "host_key": target.host_key,
        "vm_id": target.id,
    })))
}

async fn browser_ssh_session(
    app: &App,
    headers: &HeaderMap,
    id: Uuid,
) -> Result<
    (
        Arc<ssh::Access>,
        tokio::sync::OwnedSemaphorePermit,
        ssh::Target,
    ),
    ApiError,
> {
    let access = ssh_access(app, headers).await?;
    let permit = reserve_ssh_slot(&access)?;
    let target = ssh_target(app, id).await?;
    Ok((access, permit, target))
}

fn limit_ssh_upgrade(upgrade: WebSocketUpgrade) -> WebSocketUpgrade {
    upgrade
        .max_message_size(SSH_WEBSOCKET_LIMIT)
        .max_frame_size(SSH_WEBSOCKET_LIMIT)
}

pub(super) async fn ssh_transport(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    let (_access, permit, target) = browser_ssh_session(&app, &headers, id).await?;
    Ok(
        limit_ssh_upgrade(upgrade).on_upgrade(move |mut socket| async move {
            let _permit = permit;
            if let Err(error) = ssh::Access::transport(target, app.auth, headers, &mut socket).await
            {
                eprintln!("VMOtter SSH transport for {id}: {error:#}");
            }
        }),
    )
}

pub(super) async fn instance_ssh(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Query(size): Query<TerminalSize>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    let (access, permit, target) = browser_ssh_session(&app, &headers, id).await?;
    let size = (
        size.rows.unwrap_or(24).clamp(2, 300),
        size.cols.unwrap_or(80).clamp(10, 400),
    );
    Ok(
        limit_ssh_upgrade(upgrade).on_upgrade(move |mut socket| async move {
            let _permit = permit;
            if let Err(error) = access
                .terminal(target, app.auth, headers, &mut socket, size)
                .await
            {
                eprintln!("VMOtter SSH session for {id}: {error:#}");
                let _ = timeout(
                    Duration::from_secs(2),
                    socket.send(Message::Close(Some(CloseFrame {
                        code: 1011,
                        reason: "SSH connection failed".into(),
                    }))),
                )
                .await;
            }
        }),
    )
}
