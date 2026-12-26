use super::*;
use std::net::Ipv4Addr;

#[derive(Serialize)]
struct Master {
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
    phase: &'static str,
    attempt: i32,
}

#[derive(Serialize)]
struct Admission<'a> {
    action: &'a str,
    node: &'a str,
    vm_id: Uuid,
    management_ip: Ipv4Addr,
    ca_fingerprint: &'a str,
    subnet_id: Uuid,
    token_id: &'a str,
}

#[derive(Serialize)]
struct Request<'a> {
    #[serde(flatten)]
    master: &'a Master,
    mode: &'a str,
    admission: Admission<'a>,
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
    token: Option<String>,
    discovery_sha256: Option<String>,
    node_uid: Option<Uuid>,
    node_ready: Option<bool>,
}

struct Candidate {
    id: Uuid,
    name: String,
    target: ssh::Target,
    subnet: Uuid,
    port: Uuid,
    management_mac: String,
    data_mac: String,
    data_ip: Ipv4Addr,
    ca: String,
    previous_token: Option<String>,
    retry_due: bool,
    master: Master,
}

impl Candidate {
    async fn command(
        &self,
        settings: &crate::vks::managed_execution::Settings,
        action: &str,
        token_id: &str,
    ) -> Result<Reply> {
        let request = Request {
            master: &self.master,
            mode: if action == "observe" {
                "inspect"
            } else {
                "apply"
            },
            admission: Admission {
                action,
                node: &self.name,
                vm_id: self.target.id,
                management_ip: self.target.ip,
                ca_fingerprint: &self.ca,
                subnet_id: self.subnet,
                token_id,
            },
        };
        let reply: Reply = crate::vks::managed_execution::exchange(settings, &request).await?;
        ensure!(
            reply.operation_id == self.master.operation_id
                && reply.cluster_id == self.master.cluster_id
                && reply.generation == self.master.generation
                && reply.machine_id == self.master.machine_id
                && reply.host_key_fingerprint == self.master.host_key_fingerprint
                && reply.phase == "verify",
            "worker admission reply does not match its control plane"
        );
        ensure!(
            reply.outcome == "complete" && reply.ca_fingerprint.as_deref() == Some(&self.ca),
            "control plane worker admission is not ready"
        );
        Ok(reply)
    }

    fn check_current(&self, db: &mut impl postgres::GenericClient) -> Result<bool> {
        Ok(db.query_opt(
            "SELECT r.id FROM vmotter.vks_worker_reservations r
             JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.id=r.id AND j.project_id=r.project_id
             JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
             JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
             JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id
             JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
             JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.host_id=r.fleet_host_id
             WHERE r.id=$1 AND c.id=$2 AND c.generation=$3 AND h.id=$4 AND h.revision=$5
               AND b.vm_id=$6 AND j.result->>'id'=$6::uuid::text AND j.status='succeeded' AND j.deletion_state IS NULL
               AND r.state='joining' AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id)
               AND r.join_token_id IS NOT DISTINCT FROM $7 AND p.released_at IS NULL
               AND p.withdrawn_at IS NULL AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL
               AND g.subnet_id=p.subnet_id AND h.state='eligible'
               AND c.desired_state='present' AND c.observed_state='ready' AND c.control_plane_ca_fingerprint=$8
             FOR UPDATE OF r,c,h,g,j,p,b",
            &[&self.id,&self.master.cluster_id,&self.master.generation,&self.master.host_id,
              &self.master.host_revision,&self.target.id,&self.previous_token,&self.ca],
        )?.is_some())
    }
}

fn candidate(
    db: &mut postgres::Client,
    leases: &FilePath,
    subnets: &[Uuid],
) -> Result<Option<Candidate>> {
    let Some(row) = db.query_opt(
        "SELECT r.id,j.name,j.result,p.subnet_id,p.id,host(p.address),c.control_plane_ca_fingerprint,
                r.join_token_id,r.join_retry_after<=now(),
                o.id,c.id,c.project_id,c.generation,c.vpc_id,h.id,h.machine_id,host(h.management_address),
                h.host_key_fingerprint,c.kubernetes_version,h.revision,o.attempts,p.mac::text
         FROM vmotter.vks_worker_reservations r
         JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.id=r.id AND j.project_id=r.project_id
         JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
         JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
         JOIN vmotter.vks_cluster_operations o ON o.cluster_id=c.id AND o.generation=c.generation
           AND o.kind='create' AND o.state='succeeded'
         JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
         JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id AND h.revision=o.execution_host_revision
         JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
         JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.host_id=r.fleet_host_id
         JOIN vmotter.subnets s ON s.id=p.subnet_id AND s.vpc_id=c.vpc_id
         WHERE r.state='joining' AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id)
           AND j.status='succeeded' AND j.deletion_state IS NULL
           AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL AND h.state='eligible'
           AND b.vm_id::text=j.result->>'id' AND g.subnet_id=p.subnet_id
           AND p.released_at IS NULL AND p.withdrawn_at IS NULL AND s.id=ANY($1)
           AND c.desired_state='present' AND c.observed_state='ready' AND c.control_plane_ca_fingerprint IS NOT NULL
         ORDER BY r.join_checked_at NULLS FIRST,r.id LIMIT 1",
        &[&subnets],
    )? else { return Ok(None) };
    let id: Uuid = row.get(0);
    db.execute(
        "UPDATE vmotter.vks_worker_reservations SET join_checked_at=now() WHERE id=$1",
        &[&id],
    )?;
    let result: Value = row.get(2);
    let vm: Uuid = result["id"]
        .as_str()
        .context("worker VM ID missing")?
        .parse()?;
    let mac = result["management_mac"]
        .as_str()
        .context("worker management NIC missing")?;
    let ip = crate::dns::reserved_address(leases, vm, mac)?
        .context("worker management lease unavailable")?;
    let host_key = vmotter_worker::ed25519_key(
        result["ssh_host_key"]
            .as_str()
            .context("worker SSH identity missing")?,
    )?;
    Ok(Some(Candidate {
        id,
        name: row.get(1),
        target: ssh::Target {
            id: vm,
            ip,
            host_key,
        },
        subnet: row.get(3),
        port: row.get(4),
        management_mac: mac.to_ascii_lowercase(),
        data_mac: row.get(21),
        data_ip: row.get::<_, String>(5).parse()?,
        ca: row.get(6),
        previous_token: row.get(7),
        retry_due: row.get(8),
        master: Master {
            operation_id: row.get(9),
            cluster_id: row.get(10),
            project_id: row.get(11),
            generation: row.get(12),
            vpc_id: row.get(13),
            host_id: row.get(14),
            machine_id: row.get(15),
            management_address: row.get(16),
            host_key_fingerprint: row.get(17),
            kubernetes_version: row.get(18),
            host_revision: row.get(19),
            phase: "verify",
            attempt: row.get(20),
        },
    }))
}

pub(super) fn tick(app: &App, runtime: &runtime::Handle) -> Result<()> {
    let Some(settings) = &app.config.managed_vks_executor else {
        return Ok(());
    };
    let leases = app
        .config
        .vks_management_leases
        .as_deref()
        .context("VKS management leases are not configured")?;
    let access = app
        .managed_ssh
        .as_ref()
        .context("VKS managed SSH is not configured")?;
    let mut db = crate::storage::connect()?;
    if !db
        .query_one("SELECT pg_try_advisory_lock(197011,8)", &[])?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    let subnets: Vec<_> = settings.worker_subnets.iter().copied().collect();
    let Some(mut work) = candidate(&mut db, leases, &subnets)? else {
        return Ok(());
    };

    if let Some(token) = work.previous_token.as_deref() {
        runtime.block_on(work.command(settings, "revoke", token))?;
        clear_token(&mut db, &mut work)?;
    }
    let observed = runtime.block_on(work.command(settings, "observe", "000000"))?;
    if let Some(uid) = observed.node_uid {
        let ready =
            observed.node_ready == Some(true) && crate::edge::managed_lease_confirmed(work.port)?;
        record_node(&mut db, &work, uid, ready)?;
        return Ok(());
    }
    if !work.retry_due {
        return Ok(());
    }
    let _permit = runtime.block_on(access.slots.clone().acquire_owned())?;
    runtime.block_on(async {
        access
            .prepare_worker_network(&work.target, &work.management_mac, &work.data_mac, work.data_ip)
            .await?;
        access
            .check_worker_management_routes(
                &work.target,
                &work.master.management_address,
                &Default::default(),
            )
            .await
    })?;
    // The guest may first need to apply its seeded profile to obtain DHCP.
    // Never issue a join token until Edge has independently confirmed the lease.
    ensure!(
        crate::edge::managed_lease_confirmed(work.port)?,
        "worker data lease is not confirmed"
    );
    let token_id = Uuid::new_v4().simple().to_string()[..6].to_owned();
    {
        let mut tx = db.transaction()?;
        ensure!(
            work.check_current(&mut tx)?,
            "worker reservation changed before joining"
        );
        let changed = tx.execute(
            "UPDATE vmotter.vks_worker_reservations
             SET join_token_id=$2,join_retry_after=now()+interval '4 minutes',join_failure_code=NULL
             WHERE id=$1 AND join_token_id IS NULL AND node_uid IS NULL",
            &[&work.id, &token_id],
        )?;
        if changed == 0 {
            return Ok(());
        }
        tx.commit()?;
    }
    work.previous_token = Some(token_id.clone());
    let joined = (|| -> Result<()> {
        let admission = runtime.block_on(work.command(settings, "issue", &token_id))?;
        if admission.node_uid.is_some() {
            return Ok(());
        }
        let (config, hash) = join_configuration(&work, &token_id, admission)?;
        ensure!(
            work.check_current(&mut db)?,
            "worker reservation changed before kubeadm join"
        );
        runtime.block_on(access.join_worker(&work.target, &work.name, &hash, &config))
    })();
    runtime.block_on(work.command(settings, "revoke", &token_id))?;
    clear_token(&mut db, &mut work)?;
    if joined.is_err() {
        db.execute("UPDATE vmotter.vks_worker_reservations SET join_failure_code='join_confirmation_pending' WHERE id=$1 AND state='joining'", &[&work.id])?;
    }
    Ok(())
}

fn clear_token(db: &mut postgres::Client, work: &mut Candidate) -> Result<()> {
    ensure!(db.execute("UPDATE vmotter.vks_worker_reservations SET join_token_id=NULL WHERE id=$1 AND join_token_id=$2",
        &[&work.id,&work.previous_token])?==1,"worker token reservation changed");
    work.previous_token = None;
    Ok(())
}

fn record_node(db: &mut postgres::Client, work: &Candidate, uid: Uuid, ready: bool) -> Result<()> {
    let mut tx = db.transaction()?;
    ensure!(
        work.check_current(&mut tx)?,
        "worker reservation changed before saving membership"
    );
    ensure!(tx.execute(
        "UPDATE vmotter.vks_worker_reservations SET node_uid=$2,state=CASE WHEN $3 THEN 'ready' ELSE 'joining' END,
             join_failure_code=NULL WHERE id=$1 AND join_token_id IS NULL AND (node_uid IS NULL OR node_uid=$2)",
        &[&work.id,&uid,&ready],
    )?==1, "worker Kubernetes Node identity changed");
    ensure!(!uid.is_nil(), "Kubernetes returned an empty Node UID");
    ensure!(
        tx.execute(
            "UPDATE vmotter.network_port_bindings SET cluster_id=$2,node_uid=$3
         WHERE port_id=$1 AND vm_id=$4 AND (cluster_id IS NULL OR (cluster_id=$2 AND node_uid=$3))",
            &[
                &work.port,
                &work.master.cluster_id.to_string(),
                &uid,
                &work.target.id
            ],
        )? == 1,
        "worker network binding already belongs to another Kubernetes Node"
    );
    tx.execute(
        "UPDATE vmotter.jobs SET worker_node_uid=$2,worker_node_ready=$3 WHERE id=$1",
        &[&work.id, &uid.to_string(), &ready],
    )?;
    tx.commit()?;
    Ok(())
}

fn join_configuration(work: &Candidate, token_id: &str, reply: Reply) -> Result<(Vec<u8>, String)> {
    let token = reply
        .token
        .context("worker admission did not issue a token")?;
    ensure!(
        token
            .split_once('.')
            .is_some_and(|(id, secret)| id == token_id
                && secret.len() == 16
                && secret
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())),
        "invalid worker bootstrap token"
    );
    let hash = reply
        .discovery_sha256
        .context("worker admission did not provide a discovery pin")?;
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "invalid worker kubeadm discovery pin"
    );
    let ip: Ipv4Addr = work.master.management_address.parse()?;
    let config = serde_json::json!({
        "apiVersion":"kubeadm.k8s.io/v1beta4", "kind":"JoinConfiguration",
        "discovery":{"bootstrapToken":{"apiServerEndpoint":format!("{ip}:6443"),"token":token,
            "caCertHashes":[format!("sha256:{hash}")]}},
        "nodeRegistration":{"name":work.name,"criSocket":"unix:///var/run/containerd/containerd.sock",
            "kubeletExtraArgs":[{"name":"node-ip","value":work.target.ip.to_string()},
                {"name":"node-labels","value":format!("vmotter.io/worker={},{}={}",work.target.id,worker_cluster::DATA_SUBNET_LABEL,work.subnet)}]}
    });
    Ok((serde_json::to_vec(&config)?, hash))
}

#[cfg(test)]
pub(super) fn verify_saved_join(
    db: &mut postgres::Client,
    reservation: Uuid,
    cluster: Uuid,
    subnet: Uuid,
    user: Uuid,
    joined: bool,
) -> Result<()> {
    db.execute(
        "INSERT INTO vmotter.vks_control_plane_hosts(machine_id,management_address,host_key_fingerprint,region_id,zone_id,
            kubernetes_version,state,registered_by,verified_by,verified_at,verification_reference)
         SELECT gen_random_uuid(),'10.22.0.10','SHA256:'||repeat('a',43),s.region_id,s.zone_id,
            '1.38.0','eligible',$2,$2,now(),'fixture' FROM vmotter.subnets s WHERE s.id=$1",
        &[&subnet,&user],
    )?;
    db.execute(
        "INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
                SELECT $1,id FROM vmotter.vks_control_plane_hosts",
        &[&cluster],
    )?;
    db.execute(
        "INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,
            request_hash,generation,kind,state,phase,attempts,execution_host_revision)
         VALUES ($1,'alice',$2,'fixture',decode(repeat('ab',32),'hex'),1,'create','succeeded','complete',1,1)",
        &[&cluster,&user],
    )?;
    db.execute("UPDATE vmotter.vks_clusters SET control_plane_ca_fingerprint='SHA256:'||repeat('b',43) WHERE id=$1",
        &[&cluster])?;
    use base64::Engine;
    let mut blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
    blob.extend([0xA5; 32]);
    let key = format!(
        "ssh-ed25519 {}",
        base64::engine::general_purpose::STANDARD.encode(blob)
    );
    let vm = Uuid::new_v4();
    let mac = "02:12:23:34:45:56";
    let port = db.query_one(
        "SELECT p.id,p.mac::text,r.fleet_host_id FROM vmotter.vks_worker_reservations r
         JOIN vmotter.network_ports p ON p.id=r.port_id WHERE r.id=$1",
        &[&reservation],
    )?;
    let host: Uuid = port.get(2);
    let result = serde_json::json!({
        "id":vm, "ssh_host_key":key, "management_mac":mac, "private_mac":port.get::<_,String>(1)
    });
    db.execute(
        "UPDATE vmotter.jobs SET result=$2 WHERE id=$1",
        &[&reservation, &result],
    )?;
    db.execute("INSERT INTO vmotter.network_port_bindings(port_id,host_id,vm_id,bridge,tap)
                SELECT port_id,fleet_host_id,$2,'vmo_test',$3 FROM vmotter.vks_worker_reservations WHERE id=$1",
        &[&reservation,&vm,&managed_network::tap(port.get(0))])?;
    let leases = tempfile::NamedTempFile::new()?;
    fs::write(
        leases.path(),
        serde_json::json!([{"ip-address":"10.22.0.11","mac-address":mac,"expiry-time":0}])
            .to_string(),
    )?;
    if !joined {
        return Ok(());
    }
    let work = candidate(db, leases.path(), &[subnet])?.context("expected joining worker")?;
    assert_eq!(work.id, reservation);
    assert_eq!(work.target.id, vm);
    assert_eq!(work.data_mac, port.get::<_, String>(1));
    assert_eq!(work.management_mac, mac);
    let check_link = |tx: &mut postgres::Transaction<'_>| {
        managed_network::inactive_worker(tx, subnet, host, "vmo_test")
    };
    {
        let mut tx = db.transaction()?;
        assert!(check_link(&mut tx)?.is_none());
        tx.execute(
            "INSERT INTO vmotter.network_port_evidence(binding_id,state,observed_at)
             SELECT id,'inactive',now() FROM vmotter.network_port_bindings WHERE port_id=$1",
            &[&work.port],
        )?;
        assert_eq!(check_link(&mut tx)?, Some((work.name.clone(), vm)));
        assert!(managed_network::inactive_worker(&mut tx, subnet, host, "vmo_other")?.is_none());
        tx.commit()?;
    }
    let node = Uuid::new_v4();
    record_node(db, &work, node, false)?;
    assert!(record_node(db, &work, Uuid::new_v4(), true).is_err());
    record_node(db, &work, node, true)?;
    {
        let mut tx = db.transaction()?;
        assert_eq!(check_link(&mut tx)?, Some((work.name.clone(), vm)));
        tx.execute("UPDATE vmotter.network_port_evidence SET observed_at=now()-interval '2 minutes'", &[])?;
        assert!(check_link(&mut tx)?.is_none());
        for state in ["connected", "unknown", "missing", "mismatch"] {
            tx.execute("UPDATE vmotter.network_port_evidence SET state=$1,observed_at=now()", &[&state])?;
            assert!(check_link(&mut tx)?.is_none());
        }
        tx.execute("UPDATE vmotter.network_port_evidence SET state='inactive'", &[])?;
        tx.execute("UPDATE vmotter.network_port_bindings SET node_uid=gen_random_uuid() WHERE port_id=$1", &[&work.port])?;
        assert!(check_link(&mut tx)?.is_none());
        tx.rollback()?;
    }
    let row = db.query_one(
        "SELECT r.node_uid,r.state,j.worker_node_ready FROM vmotter.vks_worker_reservations r
         JOIN vmotter.jobs j ON j.id=r.id WHERE r.id=$1",
        &[&reservation],
    )?;
    assert_eq!(row.get::<_, Uuid>(0), node);
    assert_eq!(row.get::<_, String>(1), "ready");
    assert!(row.get::<_, bool>(2));
    Ok(())
}
