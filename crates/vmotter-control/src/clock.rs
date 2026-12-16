use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};

pub(crate) fn epoch_seconds() -> Result<u64, SystemTimeError> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub(crate) fn epoch_seconds_or_zero() -> u64 {
    epoch_seconds().unwrap_or_default()
}

pub(crate) fn delayed_interval(period: std::time::Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}
