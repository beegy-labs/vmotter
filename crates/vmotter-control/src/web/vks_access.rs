use super::*;
use axum::{Extension, http::uri::Authority};
use base64::Engine;
use postgres::{Client, GenericClient};
use serde_json::json;

const NAMESPACE: &str = "vmotter-workloads";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct Target {
    operation_id: Uuid,
    cluster_id: Uuid,
    project_id: String,
    generation: i64,
    vpc_id: Uuid,
    host_id: Uuid,
    machine_id: Uuid,
    management_address: String,
    host_key_fingerprint: String,
    kubernetes_version: String,
    host_revision: i64,
    api_hostname: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_hostname: Option<String>,
    #[serde(skip)]
    ca_fingerprint: String,
    #[serde(skip)]
    membership_role: String,
    phase: &'static str,
    mode: &'static str,
    attempt: i32,
}

#[derive(Serialize)]
struct Access<'a> {
    action: &'a str,
    principal_id: Uuid,
    credential_id: Uuid,
    role: &'a str,
    ca_fingerprint: &'a str,
}

#[derive(Serialize)]
struct Request<'a> {
    #[serde(flatten)]
    target: &'a Target,
    access: Access<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    operation_id: Uuid,
    cluster_id: Uuid,
    generation: i64,
    machine_id: Uuid,
    host_key_fingerprint: String,
    phase: String,
    ca_fingerprint: Option<String>,
    outcome: String,
    api_hostname: Option<String>,
    credential_id: Option<Uuid>,
    namespace: Option<String>,
    token: Option<String>,
    expires_at: Option<u64>,
    ca_data: Option<String>,
    web_gateway_prepared: Option<bool>,
}

fn access_target(
    db: &mut impl GenericClient,
    cluster: Uuid,
    project: &str,
    user: Uuid,
) -> anyhow::Result<Option<Target>> {
    let row = db.query_opt(
        "SELECT op.id,c.id,c.project_id,c.generation,c.vpc_id,h.id,h.machine_id,host(h.management_address),
                h.host_key_fingerprint,c.kubernetes_version,h.revision,c.api_hostname,c.control_plane_ca_fingerprint,
                m.role,op.attempts,c.web_hostname
         FROM vmotter.vks_clusters c
         JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3
         JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
         JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
         JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.state='eligible'
         JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
             AND op.execution_host_revision=h.revision AND op.state='succeeded'
         WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed' AND c.desired_state='present'
           AND c.observed_state='ready' AND c.api_tls_generation=c.generation
           AND c.api_hostname IS NOT NULL AND c.control_plane_ca_fingerprint IS NOT NULL
         FOR SHARE OF c,m,u,h,op",
        &[&cluster,&project,&user],
    )?;
    Ok(row.as_ref().map(target_from_row))
}

fn target_from_row(r: &postgres::Row) -> Target {
    Target {
        operation_id: r.get(0),
        cluster_id: r.get(1),
        project_id: r.get(2),
        generation: r.get(3),
        vpc_id: r.get(4),
        host_id: r.get(5),
        machine_id: r.get(6),
        management_address: r.get(7),
        host_key_fingerprint: r.get(8),
        kubernetes_version: r.get(9),
        host_revision: r.get(10),
        api_hostname: r.get(11),
        web_hostname: r.get(15),
        ca_fingerprint: r.get(12),
        membership_role: r.get(13),
        attempt: r.get(14),
        phase: "verify",
        mode: "apply",
    }
}

pub(super) async fn issue(
    State(app): State<App>,
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    Extension(auth::ReadOnly(read_only)): Extension<auth::ReadOnly>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Value>, ApiError> {
    let Some(Extension(auth::Principal(user))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    let settings = app
        .config
        .managed_vks_executor
        .as_ref()
        .filter(|s| s.api_suffix.is_some())
        .ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Managed VKS API access is unavailable.",
        ))?;
    let credential = Uuid::new_v4();
    let target = task::spawn_blocking(move || -> Result<Target,ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        let target = access_target(&mut tx,cluster,&project,user).map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND,"Managed VKS API is unavailable in this project."))?;
        let role = effective_role(&target.membership_role,read_only);
        tx.execute(
            "INSERT INTO vmotter.vks_api_credentials(id,cluster_id,project_id,principal_id,cluster_generation,role)
             VALUES ($1,$2,$3,$4,$5,$6)",
            &[&credential,&cluster,&project,&user,&target.generation,&role],
        ).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok(target)
    }).await.map_err(internal)??;

    let role = effective_role(&target.membership_role, read_only);
    let request = |action| Request {
        target: &target,
        access: Access {
            action,
            principal_id: user,
            credential_id: credential,
            role,
            ca_fingerprint: &target.ca_fingerprint,
        },
    };
    let result = async {
        let expected_hostname = format!(
            "vks-{}.{}",
            cluster.simple(),
            settings.api_suffix.as_deref().unwrap_or_default()
        );
        anyhow::ensure!(
            target.api_hostname == expected_hostname,
            "VKS API name does not match the configured suffix"
        );
        let issued: Reply =
            crate::vks::managed_execution::exchange(settings, &request("issue")).await?;
        let web_gateway_prepared = issued.web_gateway_prepared.unwrap_or(false);
        let (config, expires_at) = kubeconfig(
            &target,
            issued,
            user,
            credential,
            role,
            crate::clock::epoch_seconds()?,
        )?;
        let snapshot = target.clone();
        // Recheck authorization and target revision after the remote issuance.
        task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut db = crate::storage::connect()?;
            finalize(&mut db, &snapshot, user, credential, expires_at)
        })
        .await??;
        Ok::<_, anyhow::Error>(Json(
            json!({"kubeconfig":config,"expires_at":expires_at,"credential_id":credential,
                "web_hostname":target.web_hostname,"web_gateway_prepared":web_gateway_prepared}),
        ))
    }
    .await;
    if result.is_err() {
        let revoked =
            crate::vks::managed_execution::exchange::<_, Reply>(settings, &request("revoke"))
                .await
                .is_ok_and(|r| reply_matches(&target, &r, credential));
        let state = if revoked { "revoked" } else { "failed" };
        let _ = task::spawn_blocking(move || -> anyhow::Result<u64> {
            Ok(crate::storage::connect()?.execute(
                "UPDATE vmotter.vks_api_credentials SET state=$2 WHERE id=$1 AND state='requested'",
                &[&credential, &state],
            )?)
        })
        .await;
    }
    result.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Managed VKS kubeconfig could not be issued.",
        )
    })
}

pub(super) async fn credentials(
    Path(cluster): Path<Uuid>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let Some(Extension(auth::Principal(user))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let row = crate::storage::connect().map_err(internal)?.query_opt(
            "SELECT coalesce((SELECT jsonb_agg(to_jsonb(a) ORDER BY a.requested_at DESC,a.id) FROM (
                SELECT id,role,requested_at,expires_at,
                    CASE WHEN state='issued' AND expires_at<=now() THEN 'expired' ELSE state END AS state
                FROM vmotter.vks_api_credentials WHERE cluster_id=c.id AND project_id=c.project_id
                    AND principal_id=$3 AND expires_at IS NOT NULL
                ORDER BY requested_at DESC,id LIMIT 50
             ) a),'[]'::jsonb)
             FROM vmotter.vks_clusters c
             JOIN vmotter.project_members m ON m.project_id=c.project_id AND m.user_id=$3
             JOIN vmotter.users u ON u.id=m.user_id AND u.enabled
             WHERE c.id=$1 AND c.project_id=$2 AND c.kind='managed'",
            &[&cluster,&project,&user],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND,"Managed VKS cluster not found."))?;
        Ok(Json(row.get::<_, postgres::types::Json<Vec<Value>>>(0).0))
    }).await.map_err(internal)?
}

pub(super) async fn revoke(
    State(app): State<App>,
    Path((cluster, credential)): Path<(Uuid, Uuid)>,
    Extension(auth::ProjectScope(project)): Extension<auth::ProjectScope>,
    principal: Option<Extension<auth::Principal>>,
) -> Result<StatusCode, ApiError> {
    let Some(Extension(auth::Principal(user))) = principal else {
        return Err((StatusCode::FORBIDDEN, "A managed VKS account is required."));
    };
    let settings = app.config.managed_vks_executor.as_ref().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Managed VKS API access is unavailable.",
    ))?;
    let (target, role, revoked) = task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let row = db
            .query_opt(
                "SELECT role,state='revoked' FROM vmotter.vks_api_credentials
             WHERE id=$1 AND cluster_id=$2 AND project_id=$3 AND principal_id=$4",
                &[&credential, &cluster, &project, &user],
            )
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "VKS credential not found."))?;
        let revoked: bool = row.get(1);
        let target = if revoked {
            None
        } else {
            Some(
                access_target(&mut db, cluster, &project, user)
                    .map_err(internal)?
                    .ok_or((
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Managed VKS API access is unavailable.",
                    ))?,
            )
        };
        Ok((target, row.get::<_, String>(0), revoked))
    })
    .await
    .map_err(internal)??;
    if revoked {
        return Ok(StatusCode::NO_CONTENT);
    }
    let target = target.ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Managed VKS API access is unavailable.",
    ))?;
    let request = Request {
        target: &target,
        access: Access {
            action: "revoke",
            principal_id: user,
            credential_id: credential,
            role: &role,
            ca_fingerprint: &target.ca_fingerprint,
        },
    };
    let revoked = crate::vks::managed_execution::exchange::<_, Reply>(settings, &request)
        .await
        .is_ok_and(|reply| reply_matches(&target, &reply, credential));
    if !revoked {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "VKS credential revocation is pending.",
        ));
    }
    task::spawn_blocking(move || -> anyhow::Result<()> {
        crate::storage::connect()?.execute(
            "UPDATE vmotter.vks_api_credentials SET state='revoked' WHERE id=$1 AND principal_id=$2",
            &[&credential,&user],
        )?;
        Ok(())
    }).await.map_err(internal)?.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn reconcile_revocations(settings: crate::vks::managed_execution::Settings) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(3));
    loop {
        interval.tick().await;
        if let Err(error) = revoke_invalid_member(&settings).await {
            eprintln!("VMOtter managed VKS credential revocation: {error:#}");
        }
    }
}

fn claim_invalid_member(db: &mut Client) -> Result<Option<(Target, Uuid, Uuid)>> {
    let row = db.query_opt(
        "WITH pending AS (
            SELECT p.id,op.id AS operation_id,c.id AS cluster_id,c.project_id,c.generation,c.vpc_id,h.id AS host_id,
                h.machine_id,host(h.management_address) AS address,h.host_key_fingerprint,c.kubernetes_version,
                h.revision,c.api_hostname,c.control_plane_ca_fingerprint,p.role,op.attempts,p.principal_id
            FROM vmotter.vks_api_credentials p
            JOIN vmotter.users u ON u.id=p.principal_id
            LEFT JOIN vmotter.project_members m ON m.user_id=p.principal_id AND m.project_id=p.project_id
            JOIN vmotter.vks_clusters c ON c.id=p.cluster_id AND c.project_id=p.project_id AND c.generation=p.cluster_generation
            JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation AND op.state='succeeded'
            JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
            JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.revision=op.execution_host_revision AND h.state='eligible'
            WHERE p.state='issued' AND p.expires_at>now() AND c.kind='managed' AND c.desired_state='present'
              AND c.api_hostname IS NOT NULL AND c.control_plane_ca_fingerprint IS NOT NULL
              AND (NOT u.enabled OR m.user_id IS NULL OR (p.role='operator' AND m.role<>'operator'))
              AND (p.revocation_checked_at IS NULL OR p.revocation_checked_at<now()-interval '20 seconds')
            ORDER BY p.revocation_checked_at NULLS FIRST,p.requested_at,p.id LIMIT 1 FOR UPDATE OF p SKIP LOCKED
         )
         UPDATE vmotter.vks_api_credentials p SET revocation_checked_at=clock_timestamp()
         FROM pending n WHERE p.id=n.id
         RETURNING n.operation_id,n.cluster_id,n.project_id,n.generation,n.vpc_id,n.host_id,
             n.machine_id,n.address,n.host_key_fingerprint,n.kubernetes_version,n.revision,n.api_hostname,
             n.control_plane_ca_fingerprint,n.role,n.attempts,NULL::text,p.id,n.principal_id",
        &[],
    )?;
    Ok(row.as_ref().map(|row| (target_from_row(row),row.get(16),row.get(17))))
}

async fn revoke_invalid_member(settings: &crate::vks::managed_execution::Settings) -> Result<()> {
    let pending = task::spawn_blocking(|| claim_invalid_member(&mut crate::storage::connect()?)).await??;
    let Some((target, credential, user)) = pending else { return Ok(()) };
    let request = Request {
        target: &target,
        access: Access {
            action: "revoke",
            principal_id: user,
            credential_id: credential,
            role: &target.membership_role,
            ca_fingerprint: &target.ca_fingerprint,
        },
    };
    let receipt: Reply = timeout(Duration::from_secs(12),
        crate::vks::managed_execution::exchange(settings,&request),
    ).await??;
    ensure!(reply_matches(&target,&receipt,credential),"managed VKS revocation is not confirmed");
    task::spawn_blocking(move || -> Result<()> {
        crate::storage::connect()?.execute(
            "UPDATE vmotter.vks_api_credentials SET state='revoked'
             WHERE id=$1 AND cluster_generation=$2 AND state='issued'",
            &[&credential,&target.generation],
        )?;
        Ok(())
    }).await?
}

fn finalize(
    db: &mut Client,
    snapshot: &Target,
    user: Uuid,
    credential: Uuid,
    expiration: u64,
) -> anyhow::Result<()> {
    let mut tx = db.transaction()?;
    anyhow::ensure!(
        access_target(&mut tx, snapshot.cluster_id, &snapshot.project_id, user)?.as_ref()
            == Some(snapshot),
        "VKS access changed during token issuance"
    );
    anyhow::ensure!(tx.execute(
        "UPDATE vmotter.vks_api_credentials SET state='issued',expires_at=to_timestamp($2::bigint::double precision)
         WHERE id=$1 AND state='requested'",
        &[&credential,&i64::try_from(expiration)?],
    )?==1,"missing VKS credential request");
    tx.commit()?;
    Ok(())
}

fn effective_role(membership: &str, read_only: bool) -> &'static str {
    if !read_only && membership == "operator" {
        "operator"
    } else {
        "viewer"
    }
}

fn reply_matches(target: &Target, reply: &Reply, credential: Uuid) -> bool {
    reply.outcome == "complete"
        && reply.operation_id == target.operation_id
        && reply.cluster_id == target.cluster_id
        && reply.generation == target.generation
        && reply.machine_id == target.machine_id
        && reply.host_key_fingerprint == target.host_key_fingerprint
        && reply.phase == "verify"
        && reply.ca_fingerprint.as_deref() == Some(&target.ca_fingerprint)
        && reply.credential_id == Some(credential)
}

fn kubeconfig(
    target: &Target,
    reply: Reply,
    user: Uuid,
    credential: Uuid,
    role: &str,
    now: u64,
) -> anyhow::Result<(Value, u64)> {
    use anyhow::{Context, ensure};
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    ensure!(
        reply_matches(target, &reply, credential)
            && reply.namespace.as_deref() == Some(NAMESPACE)
            && reply.api_hostname.as_deref() == Some(&target.api_hostname),
        "invalid VKS access receipt"
    );
    let expires_at = reply
        .expires_at
        .filter(|&date| now < date && date <= now.saturating_add(615))
        .context("invalid VKS token duration")?;
    let ca = reply.ca_data.context("missing VKS API CA")?;
    let pem = String::from_utf8(STANDARD.decode(&ca)?)?;
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN CERTIFICATE-----")
        .and_then(|cert| cert.strip_suffix("-----END CERTIFICATE-----"))
        .context("invalid VKS certificate")?;
    let der = STANDARD.decode(body.split_whitespace().collect::<String>())?;
    let fingerprint = format!(
        "SHA256:{}",
        STANDARD_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, &der))
    );
    ensure!(fingerprint == target.ca_fingerprint, "VKS CA changed");
    let token = reply.token.context("missing VKS bearer token")?;
    let account = format!("u-{}-{role}", user.simple());
    let mut parts = token.split('.');
    let header = parts.next().context("missing VKS bearer header")?;
    let payload = parts.next().context("missing VKS bearer claims")?;
    let signature = parts.next().context("missing VKS bearer signature")?;
    ensure!(
        !header.is_empty() && !signature.is_empty() && parts.next().is_none(),
        "invalid VKS bearer token"
    );
    // The pinned helper obtains this token from the Kubernetes TokenRequest API.
    // Check its returned identity and expiration before presenting it to the client.
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    ensure!(
        claims["sub"].as_str()
            == Some(&format!(
                "system:serviceaccount:vmotter-vks-access:{account}"
            ))
            && claims["exp"].as_u64() == Some(expires_at)
            && claims["kubernetes.io"]["secret"]["name"]
                == format!("vks-access-{}", credential.simple()),
        "VKS token has the wrong subject or binding"
    );
    let endpoint: Authority = format!("{}:{}", target.api_hostname, vmotter_edge::KUBERNETES_API_PORT).parse()?;
    Ok((
        worker_cluster::token_kubeconfig(
            &endpoint,
            &target.api_hostname,
            &ca,
            &account,
            &token,
            Some(NAMESPACE),
        ),
        expires_at,
    ))
}

#[cfg(test)]
pub(super) fn verify_access_membership(
    db: &mut Client,
    cluster: Uuid,
    user: Uuid,
    other: Uuid,
) -> anyhow::Result<()> {
    let snap = access_target(db, cluster, "alice", user)?.expect("owner can request access");
    assert!(access_target(db, cluster, "other", user)?.is_none());
    db.execute(
        "UPDATE vmotter.project_members SET role='viewer' WHERE project_id='alice' AND user_id=$1",
        &[&other],
    )?;
    let viewer =
        access_target(db, cluster, "alice", other)?.expect("viewer can request read-only access");
    assert_eq!(effective_role(&viewer.membership_role, false), "viewer");
    let credential = Uuid::new_v4();
    db.execute(
        "INSERT INTO vmotter.vks_api_credentials(id,cluster_id,project_id,principal_id,cluster_generation,role)
         VALUES ($1,$2,'alice',$3,1,'operator')", &[&credential,&cluster,&user],
    )?;
    db.execute(
        "UPDATE vmotter.project_members SET role='viewer' WHERE project_id='alice' AND user_id=$1",
        &[&user],
    )?;
    assert!(finalize(db, &snap, user, credential, 2000).is_err());
    db.execute("UPDATE vmotter.project_members SET role='operator' WHERE project_id='alice' AND user_id=$1", &[&user])?;
    finalize(db, &snap, user, credential, 2000)?;
    assert_eq!(
        db.query_one(
            "SELECT state FROM vmotter.vks_api_credentials WHERE id=$1",
            &[&credential]
        )?
        .get::<_, String>(0),
        "issued"
    );
    assert!(claim_invalid_member(db)?.is_none());
    db.execute(
        "UPDATE vmotter.vks_api_credentials SET expires_at=now()+interval '10 minutes' WHERE id=$1",
        &[&credential],
    )?;
    assert!(claim_invalid_member(db)?.is_none());
    db.execute("UPDATE vmotter.project_members SET role='viewer' WHERE project_id='alice' AND user_id=$1", &[&user])?;
    let (target, claimed, principal) = claim_invalid_member(db)?.expect("downgrade revokes active operator token");
    assert_eq!((target.cluster_id,claimed,principal),(cluster,credential,user));
    assert!(claim_invalid_member(db)?.is_none());
    db.execute("UPDATE vmotter.project_members SET role='operator' WHERE project_id='alice' AND user_id=$1", &[&user])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};

    #[test]
    fn kubeconfig_requires_matching_ca_endpoint_and_bound_token() {
        let ca_bytes = b"test CA DER";
        let ca = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca_bytes)
        );
        let actor = Uuid::new_v4();
        let credential = Uuid::new_v4();
        let cluster = Uuid::new_v4();
        let target = Target {
            operation_id: Uuid::new_v4(),
            cluster_id: cluster,
            project_id: "test".into(),
            generation: 1,
            vpc_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            machine_id: Uuid::new_v4(),
            management_address: "10.20.1.10".into(),
            host_key_fingerprint: format!("SHA256:{}", "a".repeat(43)),
            kubernetes_version: "1.38.0".into(),
            host_revision: 1,
            api_hostname: format!("vks-{}.api.example.net", cluster.simple()),
            web_hostname: None,
            ca_fingerprint: format!(
                "SHA256:{}",
                STANDARD_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, ca_bytes))
            ),
            membership_role: "operator".into(),
            phase: "verify",
            mode: "apply",
            attempt: 3,
        };
        let token = |id: Uuid, expires: u64| {
            let body = json!({"sub":format!("system:serviceaccount:vmotter-vks-access:u-{}-viewer",actor.simple()),
                "exp":expires,"kubernetes.io":{"secret":{"name":format!("vks-access-{}",id.simple())}}});
            format!(
                "header.{}.signature",
                URL_SAFE_NO_PAD.encode(body.to_string())
            )
        };
        let make = |id, expires| Reply {
            operation_id: target.operation_id,
            cluster_id: target.cluster_id,
            generation: target.generation,
            machine_id: target.machine_id,
            host_key_fingerprint: target.host_key_fingerprint.clone(),
            phase: "verify".into(),
            ca_fingerprint: Some(target.ca_fingerprint.clone()),
            outcome: "complete".into(),
            api_hostname: Some(target.api_hostname.clone()),
            credential_id: Some(credential),
            namespace: Some(NAMESPACE.into()),
            token: Some(token(id, expires)),
            expires_at: Some(expires),
            ca_data: Some(STANDARD.encode(&ca)),
            web_gateway_prepared: None,
        };
        assert_eq!(effective_role("operator", true), "viewer");
        let (config, _) = kubeconfig(
            &target,
            make(credential, 1500),
            actor,
            credential,
            "viewer",
            1000,
        )
        .unwrap();
        assert_eq!(
            config["clusters"][0]["cluster"]["server"],
            format!("https://{}:{}", target.api_hostname, vmotter_edge::KUBERNETES_API_PORT)
        );
        assert_eq!(config["contexts"][0]["context"]["namespace"], NAMESPACE);
        assert!(
            kubeconfig(
                &target,
                make(Uuid::new_v4(), 1500),
                actor,
                credential,
                "viewer",
                1000
            )
            .is_err()
        );
        assert!(
            kubeconfig(
                &target,
                make(credential, 2000),
                actor,
                credential,
                "viewer",
                1000
            )
            .is_err()
        );
        assert!(
            kubeconfig(
                &target,
                make(credential, 1500),
                actor,
                credential,
                "operator",
                1000
            )
            .is_err()
        );
        let mut wrong = make(credential, 1500);
        wrong.ca_data = Some(
            STANDARD.encode("-----BEGIN CERTIFICATE-----\nZm9yZWlnbg==\n-----END CERTIFICATE-----"),
        );
        assert!(kubeconfig(&target, wrong, actor, credential, "viewer", 1000).is_err());
        let mut wrong = make(credential, 1500);
        wrong.api_hostname = Some("other.example.net".into());
        assert!(kubeconfig(&target, wrong, actor, credential, "viewer", 1000).is_err());
    }
}
