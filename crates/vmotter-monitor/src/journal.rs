use std::{sync::Arc, time::Duration};
use vmotter_observation::journal::{Entry, MAX_PAGE_ENTRIES};

use crate::api::Runtime;

pub async fn replicate(runtime: Arc<Runtime>) {
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut checkpoint = None;
    loop {
        interval.tick().await;
        if let Err(error) = copy_page(&runtime, &mut checkpoint).await {
            eprintln!("Monitor journal replication delayed: {error}");
        }
    }
}

async fn copy_page(runtime: &Runtime, checkpoint: &mut Option<i64>) -> anyhow::Result<()> {
    let installation = runtime.policy.installation_id();
    let after = match *checkpoint {
        Some(after) => after,
        None => runtime
            .store
            .journal_cursor(installation)
            .await
            .map_err(|_| anyhow::anyhow!("cursor unavailable"))?,
    };
    let page: Vec<Entry> = runtime.policy.journal(after).await?;
    anyhow::ensure!(
        page.len() <= MAX_PAGE_ENTRIES as usize,
        "Master journal page exceeds limit"
    );
    let mut last = after;
    for entry in &page {
        anyhow::ensure!(
            entry.id > last
                && entry.occurred_at_ms > 0
                && !entry.resource_id.is_nil()
                && !entry.action.is_empty()
                && entry.action.len() <= 80,
            "invalid Master journal record"
        );
        last = entry.id;
    }
    if !page.is_empty() {
        runtime
            .store
            .insert_journal(installation, &page)
            .await
            .map_err(|_| anyhow::anyhow!("journal write unavailable"))?;
        runtime
            .store
            .save_journal_cursor(installation, last)
            .await
            .map_err(|_| anyhow::anyhow!("journal cursor write unavailable"))?;
    }
    *checkpoint = Some(last);
    Ok(())
}
