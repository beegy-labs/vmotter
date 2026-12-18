use super::{ApiError, App, internal, reserve_ssh_slot, ssh_access, ssh_target};
use anyhow::{Result, ensure};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Management {
    Shared,
    External,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    management: Management,
    gateway_host: String,
    gateway: Ipv4Addr,
    prefix: u8,
    pub(super) dhcp_range: Option<[Ipv4Addr; 2]>,
}

impl Settings {
    pub(super) fn manages_nat(&self) -> bool {
        self.management == Management::Shared
    }

    fn registration_available(configured: Option<&Self>) -> bool {
        configured.is_none_or(|settings| settings.management == Management::External)
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            !self.gateway_host.trim().is_empty()
                && self.gateway_host.len() <= 253
                && !self.gateway_host.chars().any(char::is_control),
            "configure a guest gateway host"
        );
        let minimum_prefix = match self.gateway.octets() {
            [10, ..] => 8,
            [172, 16..=31, ..] => 12,
            [192, 168, ..] => 16,
            _ => 32,
        };
        ensure!(
            (minimum_prefix..=30).contains(&self.prefix),
            "configure a subnet within a private IPv4 range"
        );
        let gateway = u32::from(self.gateway);
        let network = self.network();
        let broadcast = network | (u32::MAX >> self.prefix);
        ensure!(
            gateway > network && gateway < broadcast,
            "the guest gateway must be a usable address"
        );
        if let Some([start, end]) = self.dhcp_range {
            let (start, end) = (u32::from(start), u32::from(end));
            ensure!(
                network < start
                    && start <= end
                    && end < broadcast
                    && !(start..=end).contains(&gateway),
                "the DHCP range must be inside the guest subnet and exclude the gateway"
            );
        }
        Ok(())
    }

    pub(super) fn prefix(&self) -> String {
        format!("{}/{}", Ipv4Addr::from(self.network()), self.prefix)
    }

    fn network(&self) -> u32 {
        u32::from(self.gateway) & (u32::MAX << (32 - self.prefix))
    }
}

pub(super) fn effective_settings(
    db: &mut impl postgres::GenericClient,
    configured: Option<&Settings>,
) -> Result<Option<Settings>> {
    let registered = if Settings::registration_available(configured) {
        db.query_opt("SELECT settings FROM vmotter.guest_network WHERE id", &[])?
            .map(|row| serde_json::from_value::<Settings>(row.get(0)))
            .transpose()?
    } else {
        None
    };
    let settings = registered.or_else(|| configured.cloned());
    if let Some(settings) = &settings {
        settings.validate()?;
    }
    Ok(settings)
}

pub(super) fn registered_prefix(
    db: &mut impl postgres::GenericClient,
    configured: Option<&Settings>,
) -> Result<Option<String>> {
    Ok(effective_settings(db, configured)?.map(|settings| settings.prefix()))
}

#[derive(Serialize)]
pub(super) struct Status {
    settings: Option<Settings>,
    subnet: Option<String>,
    registration_available: bool,
    dns_suffix: Option<String>,
    lease_file_readable: Option<bool>,
    available_leases: Option<u32>,
}

pub(super) async fn status(State(app): State<App>) -> Result<Json<Status>, ApiError> {
    let response = tokio::task::spawn_blocking(move || -> Result<_> {
        let configured = &app.config.guest_network;
        let registration_available = Settings::registration_available(configured.as_ref());
        let settings = effective_settings(&mut crate::storage::connect()?, configured.as_ref())?;
        let subnet = settings.as_ref().map(Settings::prefix);
        let range = settings.as_ref().and_then(|settings| settings.dhcp_range);
        let leases = app
            .config
            .dns
            .as_ref()
            .map(|dns| dns.lease_availability(range));
        Ok(Status {
            settings,
            subnet,
            registration_available,
            dns_suffix: app.config.dns.as_ref().map(|dns| dns.suffix.clone()),
            lease_file_readable: leases.as_ref().map(Result::is_ok),
            available_leases: leases.and_then(Result::ok).flatten(),
        })
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(Json(response))
}

pub(super) async fn register(
    State(app): State<App>,
    Json(mut settings): Json<Settings>,
) -> Result<Json<Status>, ApiError> {
    if !Settings::registration_available(app.config.guest_network.as_ref()) {
        return Err((StatusCode::CONFLICT, "Ansible manages this guest network."));
    }
    if settings.management != Management::External {
        return Err((
            StatusCode::BAD_REQUEST,
            "Only an existing external guest network can be registered.",
        ));
    }
    settings.gateway_host = settings.gateway_host.trim().to_owned();
    if settings.validate().is_err() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a private gateway and a DHCP range within its subnet.",
        ));
    }
    if app.config.workers.values().any(|worker| {
        worker
            .internal_only_gateway
            .is_some_and(|gateway| gateway != settings.gateway)
    }) {
        return Err((
            StatusCode::CONFLICT,
            "The address differs from the DHCP gateway configured on a worker.",
        ));
    }
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let prefix = settings.prefix();
        let value = serde_json::to_value(settings).map_err(internal)?;
        let mut client = crate::storage::connect().map_err(internal)?;
        let mut tx = client.transaction().map_err(internal)?;
        super::internal_network::lock_prefix_changes(&mut tx).map_err(internal)?;
        if tx
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM vmotter.subnets WHERE (external_dhcp AND prefix <> $1::text::cidr) OR (NOT external_dhcp AND prefix && $1::text::cidr))",
                &[&prefix],
            )
            .map_err(internal)?
            .get(0)
        {
            return Err((
                StatusCode::CONFLICT,
                "The guest network overlaps a registered subnet.",
            ));
        }
        tx.execute(
            "INSERT INTO vmotter.guest_network (id, settings) VALUES (true, $1)
             ON CONFLICT (id) DO UPDATE SET settings = EXCLUDED.settings",
            &[&value],
        )
        .map_err(internal)?;
        tx.commit().map_err(internal)
    })
    .await
    .map_err(internal)??;
    status(State(app)).await
}

#[derive(Serialize)]
pub(super) struct InternetCheck {
    status: &'static str,
}

pub(super) async fn check_instance(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<InternetCheck>, ApiError> {
    let access = ssh_access(&app, &headers).await?;
    let _permit = reserve_ssh_slot(&access)?;
    let target = ssh_target(&app, id).await?;
    let host = app
        .config
        .internet_probe_host
        .as_deref()
        .unwrap_or("example.com");
    let status = access
        .internet_status(&target, host)
        .await
        .unwrap_or("unverified");
    Ok(Json(InternetCheck { status }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_and_lease_range_must_fit_the_same_private_subnet() {
        let mut settings = Settings {
            management: Management::External,
            gateway_host: "gateway".into(),
            gateway: Ipv4Addr::new(172, 29, 40, 1),
            prefix: 24,
            dhcp_range: Some([
                Ipv4Addr::new(172, 29, 40, 40),
                Ipv4Addr::new(172, 29, 40, 240),
            ]),
        };
        assert!(settings.validate().is_ok());
        settings.prefix = 8;
        assert!(settings.validate().is_err());
        settings.prefix = 24;
        settings.dhcp_range = Some([settings.gateway, Ipv4Addr::new(172, 29, 40, 240)]);
        assert!(settings.validate().is_err());
        settings.dhcp_range = Some([
            Ipv4Addr::new(172, 29, 40, 40),
            Ipv4Addr::new(172, 29, 41, 40),
        ]);
        assert!(settings.validate().is_err());
    }
}
