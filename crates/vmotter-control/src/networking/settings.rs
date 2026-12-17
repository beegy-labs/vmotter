use crate::storage::connect;
use anyhow::{Context, Result};
use std::{collections::BTreeMap, net::IpAddr};

pub(crate) fn domain_settings() -> Result<(bool, u16)> {
    let row = connect()?.query_one(
        "SELECT cloudflare_enabled, http_port FROM vmotter.domain_settings WHERE id",
        &[],
    )?;
    Ok((row.get(0), row.get::<_, i32>(1) as u16))
}

pub(crate) fn default_dns_region() -> Result<Option<String>> {
    Ok(connect()?
        .query_one(
            "SELECT default_dns_region FROM vmotter.domain_settings WHERE id",
            &[],
        )?
        .get(0))
}

pub(crate) fn save_dns_region(region: &str, gateway_hostnames: &[String]) -> Result<()> {
    let mut client = connect()?;
    let mut tx = client.transaction()?;
    tx.execute(
        "UPDATE vmotter.domain_settings SET default_dns_region = $1 WHERE id",
        &[&region],
    )?;
    let conflict: bool = tx.query_one(
        "WITH assigned AS (
           UPDATE vmotter.jobs SET dns_region = $1, public_hostname = CASE
             WHEN public_http_port IS NULL AND public_hostname LIKE public_dns_label || '.public.%'
             THEN public_dns_label || '.' || $1 || substring(public_hostname from length(public_dns_label) + 1)
             ELSE public_hostname END
           WHERE dns_region IS NULL AND deletion_state IS DISTINCT FROM 'deleted'
           RETURNING public_hostname
         )
         SELECT EXISTS(SELECT 1 FROM assigned WHERE public_hostname=ANY($2))",
        &[&region, &gateway_hostnames],
    )?.get(0);
    if conflict {
        return Err(crate::edge::GatewayHostnameConflict.into());
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn regional_ingress() -> Result<BTreeMap<String, IpAddr>> {
    connect()?
        .query(
            "SELECT region, address FROM vmotter.dns_region_ingress",
            &[],
        )?
        .into_iter()
        .map(|row| {
            let address: &str = row.get(1);
            Ok((
                row.get(0),
                address.parse().context("invalid stored region address")?,
            ))
        })
        .collect()
}

pub(crate) fn save_regional_ingress(region: &str, address: Option<IpAddr>) -> Result<()> {
    let mut db = connect()?;
    if let Some(address) = address {
        db.execute(
            "INSERT INTO vmotter.dns_region_ingress (region, address) VALUES ($1, $2)
             ON CONFLICT (region) DO UPDATE SET address = excluded.address",
            &[&region, &address.to_string()],
        )?;
    } else {
        db.execute(
            "DELETE FROM vmotter.dns_region_ingress WHERE region = $1",
            &[&region],
        )?;
    }
    Ok(())
}

pub(crate) fn save_domain_settings(enabled: bool, port: Option<u16>) -> Result<()> {
    connect()?.execute(
        "UPDATE vmotter.domain_settings SET cloudflare_enabled = $1, http_port = COALESCE($2, http_port) WHERE id",
        &[&enabled, &port.map(i32::from)],
    )?;
    Ok(())
}

pub(crate) fn locked_dns_region(tx: &mut postgres::Transaction<'_>) -> Result<Option<String>> {
    Ok(tx
        .query_one(
            "SELECT default_dns_region FROM vmotter.domain_settings WHERE id FOR SHARE",
            &[],
        )?
        .get(0))
}
