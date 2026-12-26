use super::{ApiError, App, internal};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use postgres::error::SqlState;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Registration {
    Region {
        name: String,
    },
    Zone {
        region_id: Uuid,
        name: String,
    },
    Vpc {
        region_id: Uuid,
        name: String,
        project_id: Option<String>,
    },
    Subnet {
        vpc_id: Uuid,
        zone_id: Uuid,
        name: String,
        prefix: String,
    },
    Exclusion {
        prefix: String,
    },
    ReserveVni {
        subnet_id: Uuid,
    },
    SecurityGroup {
        vpc_id: Uuid,
        name: String,
    },
}

impl Registration {
    fn name(&self) -> Option<&str> {
        match self {
            Self::Region { name }
            | Self::Zone { name, .. }
            | Self::Vpc { name, .. }
            | Self::Subnet { name, .. }
            | Self::SecurityGroup { name, .. } => Some(name),
            Self::Exclusion { .. } | Self::ReserveVni { .. } => None,
        }
    }
}

pub(super) fn valid_prefix(value: &str) -> bool {
    let Some((ip, bits)) = value.split_once('/') else {
        return false;
    };
    let (Ok(ip), Ok(bits)) = (ip.parse::<Ipv4Addr>(), bits.parse::<u8>()) else {
        return false;
    };
    bits <= 32 && u32::from(ip).trailing_zeros() >= u32::from(32 - bits)
}

pub(super) async fn list(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    let enabled = !app.config.managed_subnets.is_empty();
    let vks_subnets = super::vks_project_policy::eligible_subnets(&app.config);
    let eligible_vpc = super::vks_project_policy::ELIGIBLE_VPC;
    tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let row = crate::storage::connect()?.query_one(
            &format!("SELECT jsonb_build_object(
                'placement_enabled', $1::boolean,
                'regions', (SELECT COALESCE(jsonb_agg(r ORDER BY r.name), '[]') FROM vmotter.network_regions r),
                'zones', (SELECT COALESCE(jsonb_agg(z ORDER BY z.name, z.id), '[]') FROM vmotter.network_zones z),
                'projects', (SELECT COALESCE(jsonb_agg(id ORDER BY id), '[]') FROM vmotter.projects),
                'owners', (SELECT COALESCE(jsonb_agg(o ORDER BY o.name,o.id), '[]') FROM vmotter.resource_owners o),
                'vpcs', (SELECT COALESCE(jsonb_agg(to_jsonb(v) || jsonb_build_object('vks_policy_available', {eligible_vpc}) ORDER BY v.project_id, v.name, v.id), '[]') FROM vmotter.vpcs v),
                'subnets', (SELECT COALESCE(jsonb_agg(to_jsonb(s) || jsonb_build_object(
                                'vks_profile_available', s.id=ANY($2) AND s.vni IS NOT NULL,
                                'pending_address_releases', (SELECT count(*) FROM vmotter.network_ports p
                                    WHERE p.subnet_id=s.id AND p.released_at IS NULL AND p.withdrawn_at IS NOT NULL)
                            ) ORDER BY s.name, s.id), '[]')
                            FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id = s.vpc_id),
                'exclusions', (SELECT COALESCE(jsonb_agg(prefix ORDER BY prefix), '[]') FROM vmotter.network_exclusions),
                'security_groups', (SELECT COALESCE(jsonb_agg(g ORDER BY g.name, g.id), '[]')
                    FROM vmotter.security_groups g),
                'security_group_rules', (SELECT COALESCE(jsonb_agg(r ORDER BY r.group_id, r.peer_id, r.direction, r.protocol, r.port), '[]')
                    FROM vmotter.security_group_rules r)
            )"),
            &[&enabled, &vks_subnets, &app.config.reserved_networks],
        )?;
        Ok(Json(row.get(0)))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

pub(super) async fn register(
    State(app): State<App>,
    Json(input): Json<Registration>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if input
        .name()
        .is_some_and(|name| !crate::dns::valid_region(name))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a lowercase DNS label for the resource name.",
        ));
    }
    if let Registration::Subnet { prefix, .. } | Registration::Exclusion { prefix } = &input
        && !valid_prefix(prefix)
    {
        return Err((StatusCode::BAD_REQUEST, "Use a canonical IPv4 prefix."));
    }
    tokio::task::spawn_blocking(move || insert(&app, input))
        .await
        .map_err(internal)?
        .map(|value| (StatusCode::CREATED, Json(value)))
}

pub(super) fn lock_prefix_changes(
    tx: &mut postgres::Transaction<'_>,
) -> Result<(), postgres::Error> {
    tx.query_one("SELECT pg_advisory_xact_lock(197011, 2)", &[])?;
    Ok(())
}

fn insert(app: &App, input: Registration) -> Result<Value, ApiError> {
    let mut client = crate::storage::connect().map_err(internal)?;
    let mut tx = client.transaction().map_err(internal)?;
    lock_prefix_changes(&mut tx).map_err(internal)?;
    let row = match input {
        Registration::Region { name } => tx.query_opt(
            "INSERT INTO vmotter.network_regions (name) VALUES ($1) RETURNING id",
            &[&name],
        ),
        Registration::Zone { region_id, name } => tx.query_opt(
            "INSERT INTO vmotter.network_zones (region_id, name) VALUES ($1, $2) RETURNING id",
            &[&region_id, &name],
        ),
        Registration::Vpc { region_id, name, project_id } => tx.query_opt(
            "INSERT INTO vmotter.vpcs (project_id, region_id, name)
             SELECT id,$1,$2 FROM vmotter.projects WHERE id=$3 RETURNING id",
            &[&region_id, &name, &project_id.as_deref().unwrap_or(crate::jobs::DEFAULT_PROJECT)],
        ),
        Registration::Subnet { vpc_id, zone_id, name, prefix } => {
            let legacy = super::guest_network::registered_prefix(&mut tx, app.config.guest_network.as_ref())
                .map_err(internal)?;
            tx.query_opt(
                "INSERT INTO vmotter.subnets (vpc_id, zone_id, region_id, name, prefix)
                 SELECT v.id, z.id, v.region_id, $3, $4::text::cidr
                 FROM vmotter.vpcs v JOIN vmotter.network_zones z ON z.region_id = v.region_id
                 WHERE v.id = $1 AND z.id = $2
                 AND NOT EXISTS (SELECT 1 FROM vmotter.network_exclusions e WHERE e.prefix && $4::text::cidr)
                 AND NOT COALESCE($5::text::cidr && $4::text::cidr, false)
                 AND NOT EXISTS (SELECT 1 FROM unnest($6::text[]) AS r(prefix) WHERE r.prefix::cidr && $4::text::cidr)
                 RETURNING id",
                &[&vpc_id, &zone_id, &name, &prefix, &legacy, &app.config.reserved_networks],
            )
        }
        Registration::SecurityGroup { vpc_id, name } => tx.query_opt(
            "INSERT INTO vmotter.security_groups (vpc_id, name)
             SELECT id, $2 FROM vmotter.vpcs WHERE id = $1 RETURNING id",
            &[&vpc_id, &name],
        ),
        Registration::ReserveVni { subnet_id } => {
            let row = tx.query_opt(
                "UPDATE vmotter.subnets s SET vni=COALESCE(s.vni,nextval('vmotter.managed_vni')::integer)
                 FROM vmotter.vpcs v WHERE s.id=$1 AND v.id=s.vpc_id
                 AND NOT s.external_dhcp RETURNING s.vni",
                &[&subnet_id],
            ).map_err(registration_error)?.ok_or((StatusCode::NOT_FOUND, "Managed subnet not found."))?;
            let vni: i32 = row.get(0);
            tx.commit().map_err(internal)?;
            return Ok(json!({"id":subnet_id,"vni":vni}));
        }
        Registration::Exclusion { prefix } => {
            if tx.execute(
                "INSERT INTO vmotter.network_exclusions (prefix)
                 SELECT $1::text::cidr WHERE NOT EXISTS (
                     SELECT 1 FROM vmotter.subnets WHERE prefix && $1::text::cidr
                 )",
                &[&prefix],
            ).map_err(registration_error)? == 0 {
                return Err((StatusCode::CONFLICT, "The exclusion overlaps a registered subnet."));
            }
            tx.commit().map_err(internal)?;
            return Ok(json!({ "prefix": prefix }));
        }
    }.map_err(registration_error)?;
    let row = row.ok_or((
        StatusCode::CONFLICT,
        "Check the VPC, Zone, and reserved prefixes.",
    ))?;
    let id: Uuid = row.get(0);
    tx.commit().map_err(internal)?;
    Ok(json!({ "id": id }))
}

fn registration_error(error: postgres::Error) -> ApiError {
    match error.code() {
        Some(&SqlState::CHECK_VIOLATION) => (
            StatusCode::BAD_REQUEST,
            "Use a private IPv4 subnet with usable addresses.",
        ),
        Some(
            &SqlState::UNIQUE_VIOLATION
            | &SqlState::EXCLUSION_VIOLATION
            | &SqlState::FOREIGN_KEY_VIOLATION,
        ) => (
            StatusCode::CONFLICT,
            "The resource conflicts with a registered name, prefix, or parent.",
        ),
        _ => internal(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortRequest {
    request_id: Uuid,
    subnet_id: Uuid,
}

pub(super) async fn list_ports() -> Result<Json<Value>, ApiError> {
    tokio::task::spawn_blocking(|| {
        crate::storage::connect()
            .and_then(|mut db| {
                Ok(db
                    .query_one(
                        "SELECT COALESCE(jsonb_agg(to_jsonb(p) || jsonb_build_object('security_groups',
                    (SELECT COALESCE(jsonb_agg(m.group_id ORDER BY m.group_id), '[]')
                     FROM vmotter.network_port_security_groups m WHERE m.port_id = p.id))
                    ORDER BY p.subnet_id, p.address), '[]')
                 FROM vmotter.network_ports p WHERE p.released_at IS NULL",
                        &[],
                    )?
                    .get(0))
            })
            .map(Json)
            .map_err(internal)
    })
    .await
    .map_err(internal)?
}

pub(super) fn reserve_address(
    tx: &mut postgres::Transaction<'_>,
    subnet_id: Uuid,
    request_id: Uuid,
) -> Result<(), ApiError> {
    tx.query_opt(
        "SELECT id FROM vmotter.subnets
             WHERE id = $1 AND NOT external_dhcp FOR UPDATE",
        &[&subnet_id],
    )
    .map_err(internal)?
    .ok_or((StatusCode::NOT_FOUND, "Subnet not found."))?;
    crate::networking::ipam::reserve_address(tx, subnet_id, request_id).map_err(registration_error)?;
    Ok(())
}

pub(super) async fn reserve_port(
    Json(request): Json<PortRequest>,
) -> Result<Json<Value>, ApiError> {
    tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        reserve_address(&mut tx, request.subnet_id, request.request_id)?;
        let row = tx
            .query_opt(
                "SELECT p.subnet_id, (p.released_at IS NOT NULL OR p.withdrawn_at IS NOT NULL), to_jsonb(p)
             FROM vmotter.network_ports p WHERE p.request_id = $1",
                &[&request.request_id],
            )
            .map_err(internal)?
            .ok_or((StatusCode::CONFLICT, "No usable addresses remain."))?;
        if row.get::<_, Uuid>(0) != request.subnet_id || row.get::<_, bool>(1) {
            return Err((
                StatusCode::CONFLICT,
                "This request already identifies a different or released port.",
            ));
        }
        let value = row.get(2);
        tx.commit().map_err(internal)?;
        Ok(Json(value))
    })
    .await
    .map_err(internal)?
}

pub(super) async fn release_port(
    State(app): State<App>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    tokio::task::spawn_blocking(move || {
        let mut client = crate::storage::connect().map_err(internal)?;
        let mut tx = client.transaction().map_err(internal)?;
        let port = tx.query_opt(
            "SELECT subnet_id, edge_withdrawal_required, released_at IS NOT NULL
             FROM vmotter.network_ports WHERE id=$1 FOR UPDATE",
            &[&id],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND, "Port not found."))?;
        if port.get::<_, bool>(2) {
            return Ok(());
        }
        let edge_owned = port.get::<_, bool>(1) || app.config.edge_dhcp_subnets.contains(&port.get::<_, Uuid>(0));
        if tx.query_opt("SELECT id FROM vmotter.jobs WHERE network_port_id=$1", &[&id]).map_err(internal)?.is_some() {
            return Err((StatusCode::CONFLICT, "Delete the managed VM to release this port."));
        }
        if tx.query_opt(
            "SELECT id FROM vmotter.vks_worker_reservations WHERE port_id=$1 AND state<>'released'",
            &[&id],
        ).map_err(internal)?.is_some() {
            return Err((StatusCode::CONFLICT, "A VKS worker reservation still holds this port."));
        }
        if let Some(row) = tx.query_opt(
            "SELECT coalesce(e.state='missing' AND e.last_confirmed_at IS NOT NULL AND e.observed_at > now() - INTERVAL '90 seconds', false)
             FROM vmotter.network_port_bindings b LEFT JOIN vmotter.network_port_evidence e ON e.binding_id=b.id
             WHERE b.port_id=$1",
            &[&id],
        ).map_err(internal)?
            && !row.get::<_, bool>(0)
        {
            return Err((StatusCode::CONFLICT, "Wait for the worker to confirm that the bound VM was removed."));
        }
        tx.execute("DELETE FROM vmotter.network_port_bindings WHERE port_id=$1", &[&id]).map_err(internal)?;
        let release = if edge_owned {
            "UPDATE vmotter.network_ports SET edge_withdrawal_required=true,
                withdrawn_at=coalesce(withdrawn_at, now()) WHERE id=$1"
        } else {
            "UPDATE vmotter.network_ports SET released_at=now() WHERE id=$1"
        };
        tx.execute(release, &[&id]).map_err(internal)?;
        tx.commit().map_err(internal)
    }).await.map_err(internal)??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuleRequest {
    group_id: Uuid,
    peer_id: Uuid,
    direction: String,
    protocol: String,
    port: u16,
    enabled: bool,
}

pub(super) async fn change_rule(Json(rule): Json<RuleRequest>) -> Result<StatusCode, ApiError> {
    if !matches!(rule.direction.as_str(), "ingress" | "egress")
        || !matches!(rule.protocol.as_str(), "tcp" | "udp")
        || rule.port == 0
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a direction, TCP or UDP, and a nonzero destination port.",
        ));
    }
    tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(internal)?;
        let vpc = db.query_opt(
            "SELECT v.id FROM vmotter.vpcs v JOIN vmotter.security_groups g ON g.vpc_id = v.id
             JOIN vmotter.security_groups p ON p.vpc_id = v.id
             WHERE g.id = $1 AND p.id = $2",
            &[&rule.group_id, &rule.peer_id],
        ).map_err(internal)?.ok_or((StatusCode::CONFLICT, "Both security groups must belong to the same VPC."))?;
        let vpc_id: Uuid = vpc.get(0);
        let sql = if rule.enabled {
            "INSERT INTO vmotter.security_group_rules (vpc_id, group_id, peer_id, direction, protocol, port)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM vmotter.security_group_rules
             WHERE vpc_id = $1 AND group_id = $2 AND peer_id = $3 AND direction = $4 AND protocol = $5 AND port = $6"
        };
        db.execute(sql, &[&vpc_id, &rule.group_id, &rule.peer_id, &rule.direction, &rule.protocol, &i32::from(rule.port)])
            .map_err(registration_error)?;
        Ok(StatusCode::NO_CONTENT)
    }).await.map_err(internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortGroupRequest {
    group_id: Uuid,
    enabled: bool,
}

pub(super) async fn set_port_group(
    Path(id): Path<Uuid>,
    Json(input): Json<PortGroupRequest>,
) -> Result<StatusCode, ApiError> {
    tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        tx.query_opt(
            "SELECT p.id FROM vmotter.network_ports p JOIN vmotter.subnets s ON s.id = p.subnet_id
             JOIN vmotter.security_groups g ON g.vpc_id = s.vpc_id
             WHERE p.id = $1 AND g.id = $2 AND p.released_at IS NULL AND p.withdrawn_at IS NULL
             FOR UPDATE OF p",
            &[&id, &input.group_id],
        )
        .map_err(internal)?
        .ok_or((
            StatusCode::CONFLICT,
            "The reserved port and security group must belong to the same VPC.",
        ))?;
        let sql = if input.enabled {
            "INSERT INTO vmotter.network_port_security_groups (port_id, group_id)
             VALUES ($1, $2) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM vmotter.network_port_security_groups WHERE port_id = $1 AND group_id = $2"
        };
        tx.execute(sql, &[&id, &input.group_id])
            .map_err(registration_error)?;
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BridgePolicyRequest {
    pub(super) subnet_id: Uuid,
    pub(super) bridge: String,
    pub(super) gateway_mac: Option<String>,
    pub(super) ports: std::collections::BTreeMap<Uuid, String>,
    pub(super) overlay: Option<OverlayWorker>,
    #[serde(skip)]
    pub(super) gateway_node_port: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OverlayWorker {
    pub(super) host_id: Uuid,
    pub(super) interface: String,
    #[serde(default)]
    pub(super) gateway: bool,
    #[serde(default)]
    pub(super) vks_gateway: bool,
}

fn interface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) async fn bridge_policy(
    State(app): State<App>,
    Json(mut input): Json<BridgePolicyRequest>,
) -> Result<Json<Value>, ApiError> {
    let distinct = input
        .ports
        .values()
        .collect::<std::collections::HashSet<_>>();
    if !input.bridge.starts_with("vmo_")
        || !interface_name(&input.bridge)
        || distinct.len() != input.ports.len()
        || input.ports.len() > 256
        || distinct
            .iter()
            .any(|name| !interface_name(name) || *name == &input.bridge)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a dedicated VMOtter bridge and distinct port interface names.",
        ));
    }
    if let Some(overlay) = &input.overlay {
        if !interface_name(&overlay.interface)
            || !overlay.interface.starts_with("vmx_")
            || (overlay.gateway && input.gateway_mac.is_none())
            || (overlay.vks_gateway && !overlay.gateway)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Use a dedicated VXLAN port and declare the Edge gateway MAC.",
            ));
        }
        if overlay.vks_gateway {
            input.gateway_node_port = Some(
                super::project_gateway::verified_node_port(&app, input.subnet_id)
                    .await
                    .map_err(internal)?,
            );
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::connect().map_err(internal)?;
        compile_bridge_policy(&mut db, input).map(Json)
    })
    .await
    .map_err(internal)?
}

pub(super) fn compile_bridge_policy(
    db: &mut impl postgres::GenericClient,
    input: BridgePolicyRequest,
) -> Result<Value, ApiError> {
    let ports = serde_json::to_value(&input.ports).map_err(internal)?;
    let worker = input.overlay.as_ref().map(|overlay| overlay.host_id);
    let overlay = input
        .overlay
        .as_ref()
        .map(|overlay| overlay.interface.as_str());
    let gateway = input
        .overlay
        .as_ref()
        .is_some_and(|overlay| overlay.gateway);
    let node_port = input.gateway_node_port.map(i32::from);
    let row = db.query_opt(
            "WITH subnet AS (
                SELECT s.id, s.vpc_id, s.prefix, s.zone_id, s.vni FROM vmotter.subnets s
                WHERE s.id = $1 AND NOT s.external_dhcp
                AND ($5::uuid IS NULL OR (s.vni IS NOT NULL AND EXISTS (
                    SELECT 1 FROM vmotter.fleet_hosts h JOIN vmotter.fleet_sites site ON site.id=h.site_id
                    WHERE h.id=$5 AND site.zone_id=s.zone_id
                )))
            ), selected AS (
                SELECT p.id, p.address, p.mac, input.value AS interface, b.vm_id, b.node_uid,
                       COALESCE(b.host_id <> $5::uuid,false) AS remote,
                       (j.worker_release_id IS NOT NULL OR j.managed_vks_worker_id IS NOT NULL) AS vks
                FROM jsonb_each_text($2) input
                JOIN vmotter.network_ports p ON p.id = input.key::uuid
                JOIN subnet s ON s.id = p.subnet_id
                LEFT JOIN vmotter.network_port_bindings b ON b.port_id=p.id
                LEFT JOIN vmotter.jobs j ON j.network_port_id=p.id
                LEFT JOIN vmotter.fleet_hosts host ON host.id=b.host_id
                LEFT JOIN vmotter.fleet_sites site ON site.id=host.site_id
                WHERE p.released_at IS NULL AND p.withdrawn_at IS NULL
                  AND ($5::uuid IS NULL OR (s.zone_id=site.zone_id AND input.value=b.tap)
                       OR (b.port_id IS NULL AND j.host=(SELECT worker_name FROM vmotter.fleet_hosts WHERE id=$5)
                           AND input.value='vmp_' || left(replace(p.id::text,'-',''),11)))
            ), flows AS (
                SELECT DISTINCT src.interface AS source, dst.interface AS destination,
                                out_rule.protocol, out_rule.port
                FROM selected src
                JOIN vmotter.network_port_security_groups sg ON sg.port_id = src.id
                JOIN vmotter.security_group_rules out_rule ON out_rule.group_id = sg.group_id
                JOIN vmotter.network_port_security_groups dg ON dg.group_id = out_rule.peer_id
                JOIN selected dst ON dst.id = dg.port_id AND src.id <> dst.id
                WHERE NOT (src.remote AND dst.remote) AND out_rule.direction = 'egress' AND EXISTS (
                    SELECT 1 FROM vmotter.security_group_rules in_rule
                    JOIN vmotter.network_port_security_groups receiver ON receiver.group_id = in_rule.group_id
                    JOIN vmotter.network_port_security_groups sender ON sender.group_id = in_rule.peer_id
                    WHERE receiver.port_id = dst.id AND sender.port_id = src.id
                      AND in_rule.direction = 'ingress' AND in_rule.protocol = out_rule.protocol
                      AND in_rule.port = out_rule.port
                )
                ORDER BY source, destination, protocol, port LIMIT 4097
            ), service_ports AS (
                SELECT DISTINCT p.interface, (target->>'port')::integer AS port
                FROM selected p JOIN vmotter.jobs j ON j.network_port_id=p.id
                JOIN subnet s ON true
                JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
                CROSS JOIN vmotter.edge_policy e
                CROSS JOIN LATERAL jsonb_array_elements(coalesce(e.policy->'load_balancers','[]'::jsonb)) AS pool
                JOIN vmotter.load_balancer_identities identity ON identity.hostname=pool->>'hostname'
                    AND identity.project_id=j.project_id AND identity.project_id=pool->>'project_id'
                CROSS JOIN LATERAL jsonb_array_elements(pool->'targets') AS target
                WHERE $7 AND e.id AND NOT p.remote AND NOT p.vks
                    AND j.monitoring_slot IS NULL AND j.status='succeeded' AND j.deletion_state IS NULL
                    AND p.vm_id::text=j.result->>'id' AND target->>'vm'=p.vm_id::text
                UNION
                SELECT p.interface, 22 AS port
                FROM selected p JOIN vmotter.jobs j ON j.network_port_id=p.id
                JOIN subnet s ON true JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
                WHERE $7 AND j.ssh_tls_enabled AND NOT p.remote AND NOT p.vks
                    AND j.status='succeeded' AND j.deletion_state IS NULL AND j.monitoring_slot IS NULL
                    AND j.managed_vks_worker_id IS NULL AND j.worker_group_id IS NULL AND j.worker_release_id IS NULL
                    AND p.vm_id::text=j.result->>'id' AND j.result->>'ssh_host_key' <> ''
            )
            SELECT (SELECT count(*) FROM selected), (SELECT count(*) FROM flows),
                jsonb_build_object(
                    'bridge', $3::text,
                    'overlay', $6::text, 'gateway_via_overlay', $7::boolean,
                    'dhcp', CASE WHEN $4::text IS NOT NULL THEN jsonb_build_object(
                        'gateway', host(network(subnet.prefix)::inet + 1),
                        'prefix', masklen(subnet.prefix),
                        'mac', $4
                    ) END,
                    'ports', (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                        'interface', interface, 'address', host(address), 'mac', mac,
                        'dns_label', 'p-' || replace(id::text, '-', ''), 'remote', remote, 'vks', vks
                    ) ORDER BY interface), '[]') FROM selected),
                    'gateway_ports', (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                        'destination', entry.interface, 'port', entry.port, 'until', entry.until)), '[]')
                        FROM (
                        SELECT p.interface,$8::int AS port,CASE WHEN j.deletion_state IS NULL
                            THEN floor(extract(epoch from statement_timestamp()))::bigint + 60 ELSE 0 END AS until
                        FROM selected p JOIN vmotter.jobs j ON j.result->>'id'=p.vm_id::text
                        JOIN subnet s ON true JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
                        JOIN vmotter.worker_group g ON g.id=j.worker_group_id AND g.project_id=j.project_id
                          AND g.subnet_id=s.id AND g.subnet_worker=j.host
                        WHERE $8::int IS NOT NULL AND NOT p.remote AND j.status='succeeded'
                          AND ((j.deletion_state IS NULL AND j.worker_node_ready) OR j.deletion_state IN ('queued','running','failed'))
                          AND j.network_port_id=p.id AND j.worker_node_uid=p.node_uid::text
                        UNION ALL
                        SELECT p.interface,t.node_port,CASE WHEN i.port_id IS NULL THEN 0 ELSE t.observed_until END
                        FROM selected p JOIN vmotter.vks_web_targets t ON t.port_id=p.id
                          AND t.vm_id=p.vm_id AND t.node_uid=p.node_uid
                        LEFT JOIN vmotter.vks_web_inventory i ON i.port_id=t.port_id
                          AND i.cluster_id=t.cluster_id AND i.generation=t.generation
                        WHERE $7 AND NOT p.remote AND p.vks
                        UNION ALL
                        SELECT p.interface,t.node_port,t.valid_until
                        FROM selected p JOIN vmotter.vks_web_live_alias_targets t ON t.port_id=p.id
                          AND t.vm_id=p.vm_id AND t.node_uid=p.node_uid
                        WHERE $7 AND NOT p.remote AND p.vks AND t.valid_until>floor(extract(epoch FROM statement_timestamp()))
                        ) entry),
                    'flows', (SELECT COALESCE(jsonb_agg(flows ORDER BY source, destination, protocol, port), '[]')
                              FROM flows)
                ) || CASE WHEN $6::text IS NOT NULL THEN jsonb_build_object('overlay_vni', subnet.vni)
                          ELSE '{}'::jsonb END
                  || (SELECT CASE WHEN count(*)=0 THEN '{}'::jsonb ELSE jsonb_build_object('service_ports',
                      jsonb_agg(jsonb_build_object('destination', interface, 'port', port,
                          'until', floor(extract(epoch from statement_timestamp()))::bigint + 60)
                          ORDER BY interface, port)) END FROM service_ports)
                  FROM subnet",
            &[&input.subnet_id, &ports, &input.bridge, &input.gateway_mac,&worker,&overlay,&gateway,&node_port],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND, "Subnet not found."))?;
    if row.get::<_, i64>(0) != input.ports.len() as i64 {
        return Err((
            StatusCode::CONFLICT,
            "Each port must be an active reservation in the same subnet.",
        ));
    }
    if row.get::<_, i64>(1) > 4096 {
        return Err((
            StatusCode::CONFLICT,
            "The compiled bridge policy exceeds the flow limit.",
        ));
    }
    Ok(row.get(2))
}
