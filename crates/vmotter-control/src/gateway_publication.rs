use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddrV4,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use vmotter_edge::HttpLoadBalancer;

const REPORT_WINDOW: Duration = Duration::from_secs(60);

struct Confirmation {
    issued: Instant,
    generation: i64,
    hosts: BTreeMap<String, AppliedRoute>,
    complete_until: u64,
}

struct AppliedRoute {
    until: u64,
    targets: Vec<SocketAddrV4>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EdgeStatus {
    Unconfirmed,
    Expired,
    TargetsChanged,
    Applied,
}

#[derive(Default)]
struct State {
    pending: BTreeMap<Uuid, Confirmation>,
    applied: Option<Confirmation>,
}

#[derive(Default)]
pub(crate) struct Publication(Mutex<State>);

impl Publication {
    pub(crate) fn offer(
        &self,
        generation: i64,
        observed_at: u64,
        routes: &[HttpLoadBalancer],
    ) -> Uuid {
        let token = Uuid::new_v4();
        let mut state = self.0.lock().expect("Gateway publication lock");
        let issued = Instant::now();
        state
            .pending
            .retain(|_, entry| entry.issued.elapsed() < REPORT_WINDOW);
        if state.pending.len() >= 64
            && let Some(oldest) = state
                .pending
                .iter()
                .min_by_key(|(_, entry)| entry.issued)
                .map(|(id, _)| *id)
        {
            state.pending.remove(&oldest);
        }
        let complete_until = observed_at.saturating_add(REPORT_WINDOW.as_secs());
        let hosts = routes
            .iter()
            .filter_map(|route| {
                // An installed 503 route keeps its hostname while the backend recovers.
                let until = if route.targets.is_empty() {
                    complete_until
                } else {
                    route.validity.as_ref()?.until
                };
                Some((
                    route.hostname.clone(),
                    AppliedRoute {
                        until,
                        targets: route.targets.clone(),
                    },
                ))
            })
            .collect();
        state.pending.insert(
            token,
            Confirmation {
                issued,
                generation,
                hosts,
                complete_until,
            },
        );
        token
    }

    pub(crate) fn acknowledge(&self, token: Uuid, generation: i64, applied: bool) {
        let mut state = self.0.lock().expect("Gateway publication lock");
        let Some(offer) = state.pending.remove(&token) else {
            return;
        };
        if offer.generation != generation
            || offer.issued.elapsed() >= REPORT_WINDOW
            || state
                .applied
                .as_ref()
                .is_some_and(|current| current.issued >= offer.issued)
        {
            return;
        }
        if applied {
            state.applied = Some(offer);
        }
    }

    pub(crate) fn edge_status(
        &self,
        generation: i64,
        host: &str,
        targets: &[SocketAddrV4],
        now: u64,
    ) -> EdgeStatus {
        let state = self.0.lock().expect("Gateway publication lock");
        let Some(confirmation) = state
            .applied
            .as_ref()
            .filter(|entry| entry.generation == generation)
        else {
            return EdgeStatus::Unconfirmed;
        };
        let Some(route) = confirmation.hosts.get(host) else {
            return EdgeStatus::Unconfirmed;
        };
        if now >= confirmation.complete_until || now >= route.until {
            EdgeStatus::Expired
        } else if route.targets != targets {
            EdgeStatus::TargetsChanged
        } else {
            EdgeStatus::Applied
        }
    }

    pub(crate) fn confirmed(&self, generation: i64) -> Option<BTreeSet<String>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let state = self.0.lock().expect("Gateway publication lock");
        let applied = state.applied.as_ref()?;
        if applied.generation != generation
            || now >= applied.complete_until
            || applied.hosts.values().any(|route| now >= route.until)
        {
            return None;
        }
        Some(applied.hosts.keys().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_dns_for_an_acknowledged_route_without_ready_backends() {
        let publication = Publication::default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let host = "web.example.net";
        let offer = publication.offer(
            42,
            now,
            &[HttpLoadBalancer {
                hostname: host.to_owned(),
                targets: Vec::new(),
                validity: None,
                resource_id: None,
                public: true,
                private_hostname: None,
            }],
        );
        publication.acknowledge(offer, 42, true);
        assert_eq!(
            publication.confirmed(42),
            Some(BTreeSet::from([host.to_owned()]))
        );
        assert!(matches!(
            publication.edge_status(42, host, &[], now),
            EdgeStatus::Applied
        ));
    }

    #[test]
    fn expired_confirmation_does_not_authorize_dns_changes() {
        let publication = Publication::default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let expired = publication.offer(42, now.saturating_sub(61), &[]);
        publication.acknowledge(expired, 42, true);
        assert_eq!(publication.confirmed(42), None);
    }

    #[test]
    fn ignores_unknown_failed_and_out_of_order_reports() {
        let publication = Publication::default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let routes = [HttpLoadBalancer {
            validity: Some(vmotter_edge::RouteValidity {
                from: now,
                until: now + 30,
            }),
            resource_id: None,
            hostname: "web.example.net".into(),
            targets: vec!["10.72.0.15:30180".parse().unwrap()],
            public: true,
            private_hostname: None,
        }];
        let earlier = publication.offer(4, now, &routes);
        let later = publication.offer(4, now, &[]);
        publication.acknowledge(Uuid::new_v4(), 4, true);
        assert_eq!(publication.confirmed(4), None);
        publication.acknowledge(later, 4, true);
        publication.acknowledge(earlier, 4, true);
        assert_eq!(publication.confirmed(4), Some(BTreeSet::new()));
        let failed = publication.offer(5, now, &routes);
        publication.acknowledge(failed, 5, false);
        assert_eq!(publication.confirmed(5), None);
        let current = publication.offer(5, now, &routes);
        publication.acknowledge(current, 5, true);
        assert_eq!(
            publication.confirmed(5),
            Some(BTreeSet::from(["web.example.net".to_owned()]))
        );
    }
}
