use super::*;
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr},
};
use tokio::process::Command;

const RESOLVERS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

struct Request {
    cluster: Uuid,
    uid: Uuid,
    cluster_generation: i64,
    route_generation: i64,
    hostname: String,
    assigned: String,
    challenge: Uuid,
    checked_at: String,
    reclaim: bool,
}

struct Record {
    owner: String,
    kind: String,
    ttl: u32,
    data: String,
}

fn public_ipv4(ip: Ipv4Addr) -> bool {
    match ip.octets() {
        [0 | 10 | 127 | 224..=255, ..]
        | [100, 64..=127, ..]
        | [169, 254, ..]
        | [172, 16..=31, ..]
        | [192, 0 | 168, ..]
        | [198, 18 | 19, ..] => false,
        _ => !ip.is_documentation(),
    }
}

async fn answer(
    server: Ipv4Addr,
    name: &str,
    kind: &str,
    authoritative: bool,
) -> Result<Vec<Record>> {
    let name = format!("{name}.");
    let mut command = Command::new("/usr/bin/dig");
    command.kill_on_drop(true).args([
        format!("@{server}").as_str(),
        "+tcp",
        "+time=2",
        "+tries=1",
        "+noall",
        "+comments",
        "+answer",
        name.as_str(),
        kind,
        if authoritative {
            "+norecurse"
        } else {
            "+recurse"
        },
    ]);
    let result = timeout(Duration::from_secs(3), command.output()).await??;
    ensure!(
        result.status.success() && result.stdout.len() < 65_536,
        "DNS query failed"
    );
    let answer = std::str::from_utf8(&result.stdout)?;
    let status_ok = answer.lines().any(|line| {
        line.starts_with(";; ->>HEADER<<-")
            && (line.contains("status: NOERROR,") || line.contains("status: NXDOMAIN,"))
    });
    let aa = answer
        .lines()
        .filter_map(|line| line.strip_prefix(";; flags: "))
        .any(|line| {
            line.split(';')
                .next()
                .is_some_and(|flags| flags.split_whitespace().any(|flag| flag == "aa"))
        });
    ensure!(
        status_ok && (!authoritative || aa),
        "DNS response unavailable"
    );
    let mut records = Vec::new();
    for line in answer
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(';'))
    {
        let mut parts = line.split_whitespace();
        let owner = parts.next().context("missing DNS record owner")?;
        let ttl = parts.next().context("missing DNS record TTL")?;
        let class = parts.next();
        let rr_type = parts.next();
        if class == Some("IN") {
            records.push(Record {
                owner: owner.trim_end_matches('.').to_ascii_lowercase(),
                kind: rr_type.context("missing DNS record type")?.into(),
                ttl: ttl.parse()?,
                data: parts.collect::<Vec<_>>().join(" "),
            });
        }
    }
    Ok(records)
}

async fn lookup(
    server: Ipv4Addr,
    name: &str,
    kind: &str,
    authoritative: bool,
) -> Result<Vec<Record>> {
    Ok(answer(server, name, kind, authoritative)
        .await?
        .into_iter()
        .filter(|record| record.owner == name && record.kind == kind)
        .collect())
}

fn address_matches(
    records: &[Record],
    request: &Request,
    allowed: &BTreeSet<IpAddr>,
) -> Result<Option<bool>> {
    let aliases: Vec<_> = records
        .iter()
        .filter(|record| record.kind == "CNAME")
        .collect();
    if aliases.len() > 1
        || aliases.iter().any(|record| {
            record.owner != request.hostname
                || !record
                    .data
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(&request.assigned)
        })
    {
        return Ok(None);
    }
    let owner = if aliases.is_empty() {
        &request.hostname
    } else {
        &request.assigned
    };
    let mut found = false;
    for record in records
        .iter()
        .filter(|record| matches!(record.kind.as_str(), "A" | "AAAA"))
    {
        if &record.owner != owner || !allowed.contains(&record.data.parse::<IpAddr>()?) {
            return Ok(None);
        }
        found = true;
    }
    Ok(Some(found))
}

async fn authority(name: &str, resolver: Ipv4Addr) -> Result<Option<Ipv4Addr>> {
    let mut zone = name;
    for _ in 0..16 {
        if !zone.contains('.') {
            break;
        }
        let records = lookup(resolver, zone, "NS", false).await?;
        for ns in records.into_iter().take(4) {
            let ns = ns.data.trim_end_matches('.').to_ascii_lowercase();
            if !vmotter_edge::valid_hostname(&ns) {
                continue;
            }
            for ip in lookup(resolver, &ns, "A", false).await? {
                if let Ok(ip) = ip.data.parse()
                    && public_ipv4(ip)
                {
                    return Ok(Some(ip));
                }
            }
        }
        zone = zone.split_once('.').context("missing DNS parent")?.1;
    }
    Ok(None)
}

fn cname_ttl(records: &[Record], assigned: &str) -> Option<u32> {
    match records {
        [record]
            if record
                .data
                .trim_end_matches('.')
                .eq_ignore_ascii_case(assigned) =>
        {
            Some(record.ttl)
        }
        _ => None,
    }
}

async fn verify(request: &Request, allowed: &BTreeSet<IpAddr>) -> Result<Option<u32>> {
    let host = &request.hostname;
    let Some(authority) = authority(host, RESOLVERS[0]).await? else {
        return Ok(None);
    };
    let mut ttl = 60;
    let mut need_txt = request.reclaim;
    for (server, authoritative) in [
        (authority, true),
        (RESOLVERS[0], false),
        (RESOLVERS[1], false),
    ] {
        let records = lookup(server, host, "CNAME", authoritative).await?;
        if records.is_empty() {
            need_txt = true;
        } else if let Some(cname_ttl) = cname_ttl(&records, &request.assigned) {
            if authoritative {
                ttl = ttl.min(cname_ttl);
            }
        } else {
            return Ok(None);
        }
    }
    if need_txt {
        let txt = format!("_vmotter.{host}");
        let Some(txt_authority) = self::authority(&txt, RESOLVERS[0]).await? else {
            return Ok(None);
        };
        let expected = format!("\"vmotter-vks={}\"", request.challenge);
        for (server, authoritative) in [
            (txt_authority, true),
            (RESOLVERS[0], false),
            (RESOLVERS[1], false),
        ] {
            let records = lookup(server, &txt, "TXT", authoritative).await?;
            let Some(record) = records.iter().find(|record| record.data == expected) else {
                return Ok(None);
            };
            if authoritative {
                ttl = ttl.min(record.ttl);
            }
        }
    }
    for server in RESOLVERS {
        let mut found = false;
        for kind in ["A", "AAAA"] {
            let records = answer(server, host, kind, false).await?;
            let Some(got_address) = address_matches(&records, request, allowed)? else {
                return Ok(None);
            };
            found |= got_address;
        }
        if !found {
            return Ok(None);
        }
    }
    // The authoritative ownership TTL bounds the proof. Cached answers are
    // checked again on each refresh, even when their remaining TTL is near zero.
    Ok((ttl > 0).then_some(ttl))
}

pub(super) async fn observe(addresses: BTreeSet<IpAddr>) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(3));
    loop {
        interval.tick().await;
        if let Err(error) = refresh(&addresses).await {
            eprintln!("VMOtter VKS alias DNS observation: {error:#}");
        }
    }
}

async fn refresh(allowed: &BTreeSet<IpAddr>) -> Result<()> {
    let request = task::spawn_blocking(|| -> Result<Option<Request>> {
        Ok(crate::storage::connect()?.query_opt(
            "WITH candidate AS (
                SELECT a.cluster_id,a.hostname,a.route_uid,c.web_hostname,
                    EXISTS (SELECT 1 FROM vmotter.vks_web_alias_owners o WHERE o.hostname=a.hostname
                        AND (o.cluster_id,o.route_uid,o.cluster_generation,o.route_generation)<>
                            (a.cluster_id,a.route_uid,a.cluster_generation,a.route_generation)) AS reclaim
                FROM vmotter.vks_web_alias_requests a JOIN vmotter.vks_clusters c ON c.id=a.cluster_id
                WHERE a.cluster_generation=c.generation AND c.desired_state='present' AND c.observed_state='ready'
                  AND c.web_hostname IS NOT NULL AND a.observed_until>clock_timestamp()
                  AND (a.dns_checked_at IS NULL OR a.dns_checked_at<clock_timestamp()-interval '15 seconds')
                  AND NOT EXISTS (SELECT 1 FROM vmotter.vks_web_alias_requests b
                      WHERE b.cluster_id=a.cluster_id AND b.hostname=a.hostname AND b.route_uid<>a.route_uid
                        AND b.cluster_generation=a.cluster_generation AND b.observed_until>clock_timestamp())
                ORDER BY a.dns_checked_at NULLS FIRST,a.hostname LIMIT 1 FOR UPDATE OF a SKIP LOCKED
            )
            UPDATE vmotter.vks_web_alias_requests a SET dns_checked_at=clock_timestamp()
            FROM candidate c WHERE (a.cluster_id,a.hostname,a.route_uid)=(c.cluster_id,c.hostname,c.route_uid)
            RETURNING a.cluster_id,a.route_uid,a.cluster_generation,a.route_generation,a.hostname,c.web_hostname,
                a.ownership_challenge,a.dns_checked_at::text,c.reclaim", &[],
        )?.map(|r| Request {
            cluster:r.get(0), uid:r.get(1), cluster_generation:r.get(2), route_generation:r.get(3),
            hostname:r.get(4), assigned:r.get(5), challenge:r.get(6), checked_at:r.get(7), reclaim:r.get(8),
        }))
    }).await??;
    let Some(request) = request else {
        return Ok(());
    };
    let started = tokio::time::Instant::now();
    let Some(ttl) = timeout(Duration::from_secs(12), verify(&request, allowed)).await?? else {
        task::spawn_blocking(move || publish(request, 0)).await??;
        return Ok(());
    };
    let ttl = ttl.saturating_sub(started.elapsed().as_secs().min(u64::from(ttl)) as u32);
    task::spawn_blocking(move || publish(request, ttl)).await??;
    Ok(())
}

fn publish(request: Request, ttl: u32) -> Result<()> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let matching = tx.query_opt(
        "SELECT 1 FROM vmotter.vks_web_alias_requests a JOIN vmotter.vks_clusters c ON c.id=a.cluster_id
         WHERE a.hostname=$1 AND a.cluster_id=$2 AND a.route_uid=$3 AND a.cluster_generation=$4
           AND a.route_generation=$5 AND a.dns_checked_at=$6::text::timestamptz
           AND a.observed_until>clock_timestamp() AND a.cluster_generation=c.generation
           AND c.desired_state='present' AND c.observed_state='ready' AND c.web_hostname=$7
         FOR UPDATE OF a FOR SHARE OF c",
        &[&request.hostname,&request.cluster,&request.uid,&request.cluster_generation,
          &request.route_generation,&request.checked_at,&request.assigned],
    )?;
    if matching.is_some() {
        if ttl == 0 {
            tx.execute(
                "UPDATE vmotter.vks_web_alias_owners SET verified_until=least(verified_until,clock_timestamp())
                 WHERE hostname=$1 AND cluster_id=$2 AND route_uid=$3 AND cluster_generation=$4 AND route_generation=$5",
                &[&request.hostname,&request.cluster,&request.uid,&request.cluster_generation,&request.route_generation],
            )?;
        } else {
            tx.execute(
                "INSERT INTO vmotter.vks_web_alias_owners
                    (hostname,cluster_id,route_uid,cluster_generation,route_generation,verified_until)
                 VALUES ($1,$2,$3,$4,$5,clock_timestamp()+make_interval(secs=>$6::int))
                 ON CONFLICT (hostname) DO UPDATE SET verified_until=excluded.verified_until,
                    cluster_id=excluded.cluster_id,route_uid=excluded.route_uid,
                    cluster_generation=excluded.cluster_generation,route_generation=excluded.route_generation,
                    gateway_checked_at=CASE WHEN
                        (vks_web_alias_owners.cluster_id,vks_web_alias_owners.route_uid,
                         vks_web_alias_owners.cluster_generation,vks_web_alias_owners.route_generation)
                        =(excluded.cluster_id,excluded.route_uid,excluded.cluster_generation,excluded.route_generation)
                        THEN vks_web_alias_owners.gateway_checked_at END
                 WHERE (vks_web_alias_owners.cluster_id,vks_web_alias_owners.route_uid,
                        vks_web_alias_owners.cluster_generation,vks_web_alias_owners.route_generation)
                       =(excluded.cluster_id,excluded.route_uid,excluded.cluster_generation,excluded.route_generation)
                    OR ($7 AND vks_web_alias_owners.verified_until+interval '65 seconds'<clock_timestamp())",
                &[&request.hostname,&request.cluster,&request.uid,&request.cluster_generation,&request.route_generation,&(ttl as i32),&request.reclaim],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(super) async fn observe_gateways(settings: crate::vks::managed_execution::Settings, leases: PathBuf) {
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(4));
    loop {
        interval.tick().await;
        if let Err(error) = refresh_gateway(&settings, leases.clone()).await {
            eprintln!("VMOtter VKS alias Gateway observation: {error:#}");
        }
    }
}

async fn refresh_gateway(settings: &crate::vks::managed_execution::Settings, leases: PathBuf) -> Result<()> {
    let item = task::spawn_blocking(|| -> Result<Option<(Value, String, String)>> {
        Ok(crate::storage::connect()?.query_opt(
            "WITH candidates AS (
                 SELECT o.hostname,c.control_plane_ca_fingerprint,jsonb_build_object(
                     'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,'generation',c.generation,
                     'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,'management_address',host(h.management_address),
                     'host_key_fingerprint',h.host_key_fingerprint,'kubernetes_version',c.kubernetes_version,
                     'host_revision',h.revision,'phase','verify','mode','apply','attempt',op.attempts,
                     'web_hostname',c.web_hostname,'gateway_alias',jsonb_build_object(
                         'hostname',o.hostname,'name',a.route_name,'uid',o.route_uid,'generation',a.route_generation)
                 ) AS work
                 FROM vmotter.vks_web_alias_owners o
                 JOIN vmotter.vks_web_alias_requests a ON
                    (a.hostname,a.cluster_id,a.cluster_generation,a.route_uid,a.route_generation)=
                    (o.hostname,o.cluster_id,o.cluster_generation,o.route_uid,o.route_generation)
                 JOIN vmotter.vks_clusters c ON c.id=o.cluster_id AND c.generation=o.cluster_generation
                 JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
                    AND op.kind='create' AND op.state='succeeded'
                 JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
                 JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.state='eligible'
                    AND h.revision=op.execution_host_revision
                 WHERE least(o.verified_until,a.observed_until)>clock_timestamp()
                    AND c.desired_state='present' AND c.observed_state='ready' AND c.control_plane_ca_fingerprint IS NOT NULL
                    AND NOT EXISTS (
                        SELECT 1 FROM vmotter.vks_web_alias_requests b
                        WHERE (b.cluster_id,b.hostname,b.cluster_generation)=(a.cluster_id,a.hostname,a.cluster_generation)
                          AND b.route_uid<>a.route_uid AND b.observed_until>clock_timestamp()
                    )
                    AND (o.gateway_checked_at IS NULL OR o.gateway_checked_at<clock_timestamp()-interval '12 seconds')
                 ORDER BY o.gateway_checked_at NULLS FIRST,o.hostname LIMIT 1 FOR UPDATE OF o SKIP LOCKED
             )
             UPDATE vmotter.vks_web_alias_owners o SET gateway_checked_at=clock_timestamp()
             FROM candidates c WHERE c.hostname=o.hostname RETURNING c.work,c.control_plane_ca_fingerprint,o.gateway_checked_at::text",
             &[],
        )?.map(|row| (row.get(0),row.get(1),row.get(2))))
    }).await??;
    let Some((work, ca, checked_at)) = item else {
        return Ok(());
    };
    let proof: Value = timeout(
        Duration::from_secs(12),
        crate::vks::managed_execution::exchange(settings, &work),
    )
    .await??;
    if proof["outcome"] != "complete" {
        anyhow::bail!("host has not verified the alias Gateway ({})", proof["outcome"]);
    }
    ensure!(
        proof["ca_fingerprint"] == ca
            && [
                "operation_id",
                "cluster_id",
                "generation",
                "machine_id",
                "host_key_fingerprint",
                "phase",
                "web_hostname",
                "gateway_alias"
            ]
            .iter()
            .all(|key| proof[*key] == work[*key]),
        "alias Gateway proof does not match its cluster"
    );
    let node_port = proof["node_port"]
        .as_i64()
        .filter(|port| (30000..=32767).contains(port))
        .context("invalid alias Gateway NodePort")? as i32;
    let certificate_until = proof["certificate_until"]
        .as_i64()
        .context("missing alias certificate expiry")?;
    ensure!(
        proof["workers"]
            .as_array()
            .is_some_and(|workers| !workers.is_empty() && workers.len() <= 32),
        "invalid alias Gateway worker evidence"
    );
    let subnets: Vec<_> = settings.worker_subnets.iter().copied().collect();
    task::spawn_blocking(move || -> Result<()> {
        let alias = &work["gateway_alias"];
        let hostname = alias["hostname"].as_str().context("missing alias hostname")?;
        let cluster: Uuid = serde_json::from_value(work["cluster_id"].clone())?;
        let route_uid: Uuid = serde_json::from_value(alias["uid"].clone())?;
        let machine: Uuid = serde_json::from_value(work["machine_id"].clone())?;
        let generation = work["generation"].as_i64().context("missing cluster generation")?;
        let route_generation = alias["generation"].as_i64().context("missing alias generation")?;
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let matches = tx.query_opt(
            "SELECT 1 FROM vmotter.vks_web_alias_owners o
             JOIN vmotter.vks_web_alias_requests a ON (a.hostname,a.cluster_id,a.cluster_generation,a.route_uid,a.route_generation)
                =(o.hostname,o.cluster_id,o.cluster_generation,o.route_uid,o.route_generation)
             JOIN vmotter.vks_clusters c ON c.id=o.cluster_id AND c.generation=o.cluster_generation
             JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
             JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id AND h.state='eligible'
             WHERE (o.hostname,o.cluster_id,o.cluster_generation,o.route_uid,o.route_generation)=($1,$2,$3,$4,$5)
               AND least(o.verified_until,a.observed_until)>clock_timestamp()
               AND h.machine_id=$6 AND h.revision=$7 AND c.control_plane_ca_fingerprint=$8
               AND o.gateway_checked_at=$9::text::timestamptz
               AND c.desired_state='present' AND c.observed_state='ready' FOR SHARE OF a,o,c,h",
            &[&hostname,&cluster,&generation,&route_uid,&route_generation,&machine,&work["host_revision"].as_i64(),&ca,&checked_at],
        )?;
        if matches.is_none() { return Ok(()) }
        // The control plane probes the kubelet's management address. Edge must
        // forward only to the separately reserved and observed workload address.
        let mut verified_workers = Vec::new();
        for row in tx.query(
            "SELECT i.node_uid,i.vm_id,i.subnet_id,host(i.address),
                    host(n.address),j.result->>'management_mac'
             FROM vmotter.vks_web_inventory i
             JOIN vmotter.jobs j ON j.network_port_id=i.port_id
                 AND j.result->>'id'=i.vm_id::text AND j.worker_node_uid=i.node_uid::text
                 AND j.status='succeeded' AND j.deletion_state IS NULL
             JOIN jsonb_to_recordset($3::jsonb) AS n(uid uuid,vm_id uuid,subnet_id uuid,address inet)
                ON (n.uid,n.vm_id,n.subnet_id)=(i.node_uid,i.vm_id,i.subnet_id)
             WHERE i.cluster_id=$1 AND i.generation=$2 AND n.address IS NOT NULL",
            &[&cluster,&generation,&proof["workers"]],
        )? {
            let vm_id: Uuid = row.get(1);
            let management_address: Ipv4Addr = row.get::<_, String>(4).parse()?;
            let Some(mac) = row.get::<_, Option<String>>(5) else { continue };
            if crate::dns::reserved_address(&leases, vm_id, &mac)? == Some(management_address) {
                verified_workers.push(serde_json::json!({
                    "uid": row.get::<_, Uuid>(0), "vm_id": vm_id,
                    "subnet_id": row.get::<_, Uuid>(2), "address": row.get::<_, String>(3),
                }));
            }
        }
        let has_verified_worker = !verified_workers.is_empty();
        tx.execute("UPDATE vmotter.vks_web_alias_targets SET observed_until=0 WHERE hostname=$1", &[&hostname])?;
        tx.execute(
            "INSERT INTO vmotter.vks_web_alias_targets
               (hostname,port_id,cluster_id,cluster_generation,route_uid,route_generation,vm_id,node_uid,address,node_port,observed_until)
             SELECT $1,i.port_id,i.cluster_id,i.generation,$4,$5,i.vm_id,i.node_uid,i.address,$6,
                 least(i.expires_at,$9,floor(extract(epoch FROM clock_timestamp()))::bigint+45)
             FROM vmotter.vks_web_inventory i
             JOIN jsonb_to_recordset($7::jsonb) AS n(uid uuid,vm_id uuid,subnet_id uuid,address inet)
                ON (n.uid,n.vm_id,n.subnet_id,n.address)=(i.node_uid,i.vm_id,i.subnet_id,i.address)
             WHERE i.cluster_id=$2 AND i.generation=$3 AND i.subnet_id=ANY($8)
             ON CONFLICT (hostname,port_id) DO UPDATE SET cluster_id=excluded.cluster_id,
                cluster_generation=excluded.cluster_generation,route_uid=excluded.route_uid,
                route_generation=excluded.route_generation,vm_id=excluded.vm_id,node_uid=excluded.node_uid,
                address=excluded.address,node_port=excluded.node_port,observed_until=excluded.observed_until,
                bridge_until=CASE WHEN (vks_web_alias_targets.cluster_id,vks_web_alias_targets.cluster_generation,
                   vks_web_alias_targets.route_uid,vks_web_alias_targets.route_generation,vks_web_alias_targets.vm_id,
                   vks_web_alias_targets.node_uid,vks_web_alias_targets.address,vks_web_alias_targets.node_port)
                   =(excluded.cluster_id,excluded.cluster_generation,excluded.route_uid,excluded.route_generation,
                     excluded.vm_id,excluded.node_uid,excluded.address,excluded.node_port)
                   THEN vks_web_alias_targets.bridge_until ELSE 0 END",
            &[&hostname,&cluster,&generation,&route_uid,&route_generation,&node_port,&Value::Array(verified_workers),&subnets,&certificate_until],
        )?;
        tx.commit()?;
        ensure!(has_verified_worker, "alias Gateway has no worker with matching DHCP leases");
        Ok(())
    }).await??;
    Ok(())
}

pub(super) fn routes(
    subnets: &BTreeSet<Uuid>,
    observed: u64,
    limit: usize,
) -> Result<Vec<(vmotter_edge::WebAliasRoute, Uuid)>> {
    let subnets: Vec<_> = subnets.iter().copied().collect();
    let rows = crate::storage::connect()?.query(
        "WITH eligible AS (
             SELECT hostname,host(address) AS address,node_port,route_uid,cluster_generation,
                route_generation,port_id,vm_id,node_uid,least(valid_until,bridge_until) AS expiry,subnet_id,
                row_number() OVER (PARTITION BY hostname ORDER BY port_id) AS position
             FROM vmotter.vks_web_live_alias_targets
             WHERE subnet_id=ANY($1) AND least(valid_until,bridge_until)>$2
         )
         SELECT hostname,address,node_port,route_uid,cluster_generation,route_generation,
            port_id,vm_id,node_uid,expiry,subnet_id
         FROM eligible WHERE position<=4 ORDER BY position,hostname LIMIT $3",
        &[&subnets,&i64::try_from(observed)?,&i64::try_from(limit)?],
    )?;
    rows.into_iter()
        .map(|row| {
            Ok((
                vmotter_edge::WebAliasRoute {
                    hostname: row.get(0),
                    target: std::net::SocketAddrV4::new(
                        row.get::<_, String>(1).parse()?,
                        u16::try_from(row.get::<_, i32>(2))?,
                    ),
                    route_uid: row.get(3),
                    cluster_generation: row.get(4),
                    route_generation: row.get(5),
                    port_id: row.get(6),
                    vm_id: row.get(7),
                    node_uid: row.get(8),
                    validity: vmotter_edge::RouteValidity {
                        from: observed.saturating_sub(2),
                        until: u64::try_from(row.get::<_, i64>(9))?
                            .min(observed.saturating_add(60)),
                    },
                },
                row.get(10),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            cluster: Uuid::new_v4(),
            uid: Uuid::new_v4(),
            cluster_generation: 1,
            route_generation: 1,
            hostname: "test.example.com".into(),
            assigned: "vks-test.web.example.com".into(),
            challenge: Uuid::new_v4(),
            checked_at: "2026-01-01 00:00:00+00".into(),
            reclaim: false,
        }
    }

    fn record(owner: &str, kind: &str, data: &str) -> Record {
        Record {
            owner: owner.into(),
            kind: kind.into(),
            ttl: 45,
            data: data.into(),
        }
    }

    #[test]
    fn address_response_cannot_switch_cname_target_or_supply_unapproved_addresses() -> Result<()> {
        let request = request();
        let allowed = ["203.0.113.3".parse()?].into_iter().collect();
        let alias = record(&request.hostname, "CNAME", "vks-test.web.example.com.");
        let good = record(&request.assigned, "A", "203.0.113.3");
        assert_eq!(
            address_matches(&[alias, good], &request, &allowed)?,
            Some(true)
        );
        let alias = record(&request.hostname, "CNAME", "tunnel.example.com.");
        assert_eq!(address_matches(&[alias], &request, &allowed)?, None);
        let unapproved = record(&request.hostname, "AAAA", "2001:db8::3");
        assert_eq!(address_matches(&[unapproved], &request, &allowed)?, None);
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn schema_compiles_alias_gateway_and_policy_queries() -> Result<()> {
        crate::storage::initialize()?;
        assert!(routes(&[Uuid::new_v4()].into_iter().collect(), 1, 24)?.is_empty());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let settings = serde_json::from_value(serde_json::json!({"helper":"/unused"}))?;
        runtime.block_on(refresh_gateway(&settings, PathBuf::from("/unused")))?;
        runtime.block_on(refresh(&BTreeSet::new()))?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('alias-test','alias-test');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('alias-test','unused');
             INSERT INTO vmotter.network_regions(name) VALUES ('alias-test');
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
                 SELECT 'alias-test',id,'alias-test' FROM vmotter.network_regions WHERE name='alias-test';",
        )?;
        let mut first = request();
        let mut second = request();
        for (index, request) in [&mut first, &mut second].into_iter().enumerate() {
            request.assigned = format!("vks-{}.web.example.com", request.cluster.simple());
            db.execute(
                "INSERT INTO vmotter.vks_clusters
                    (id,kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,
                     desired_state,observed_state,web_hostname)
                 SELECT $1,'managed',$2,v.project_id,u.id,v.region_id,v.id,'1.36.1','present','ready',$3
                 FROM vmotter.vpcs v JOIN vmotter.users u ON u.username='alias-test' WHERE v.project_id='alias-test'",
                &[&request.cluster,&format!("alias-{index}"),&request.assigned],
            )?;
            request.checked_at = db.query_one(
                "INSERT INTO vmotter.vks_web_alias_requests
                    (cluster_id,hostname,cluster_generation,route_uid,route_name,route_generation,
                     observed_until,dns_checked_at)
                 VALUES($1,$2,1,$3,'test',1,clock_timestamp()+interval '60 seconds',clock_timestamp())
                 RETURNING dns_checked_at::text", &[&request.cluster,&request.hostname,&request.uid],
            )?.get(0);
        }
        let (try_first, try_second) = std::thread::scope(|scope| {
            let a = scope.spawn(|| publish(first, 60));
            let b = scope.spawn(|| publish(second, 60));
            (a.join().unwrap(), b.join().unwrap())
        });
        try_first?;
        try_second?;
        assert_eq!(db.query_one(
            "SELECT count(*) FROM vmotter.vks_web_alias_owners WHERE hostname='test.example.com'
                AND verified_until>clock_timestamp()", &[],
        )?.get::<_,i64>(0),1);
        Ok(())
    }
}
