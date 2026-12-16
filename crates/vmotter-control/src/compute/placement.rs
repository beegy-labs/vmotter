use std::{cmp::Reverse, collections::BTreeMap};
use vmotter_worker::Capacity;

// Eligibility (including storage probes) is resolved before ranking.
pub(crate) fn select(
    candidates: Vec<(String, Capacity)>,
    placements: &BTreeMap<String, i64>,
    preferred: Option<&str>,
    previous: Option<&str>,
) -> Option<String> {
    candidates
        .iter()
        .max_by_key(|(name, capacity)| {
            rank(
                name,
                placements.get(name).copied().unwrap_or_default(),
                preferred,
                previous,
                capacity.available_memory_mib,
                capacity.available_vcpus,
            )
        })
        .map(|(name, _)| name.clone())
}

fn rank<'a>(
    name: &'a str,
    count: i64,
    preferred: Option<&str>,
    previous: Option<&str>,
    memory: u32,
    cpu: u32,
) -> impl Ord + use<'a> {
    (
        Reverse(count),
        previous != Some(name),
        preferred == Some(name),
        memory,
        cpu,
        Reverse(name),
    )
}

#[cfg(test)]
mod tests {
    use super::rank;

    #[test]
    fn spread_precedes_replacement_and_preference() {
        let score = |name, count| rank(name, count, Some("a"), Some("a"), 100, 4);
        assert!(score("a", 0) > score("b", 1));
        assert!(score("b", 0) > score("a", 0));
        assert!(rank("a", 0, Some("a"), None, 1, 1) > rank("b", 0, Some("a"), None, 100, 4));
    }

    #[test]
    fn ties_use_memory_then_cpu_then_stable_name() {
        let score = |name, memory, cpu| rank(name, 0, None, None, memory, cpu);
        assert!(score("b", 2, 1) > score("a", 1, 8));
        assert!(score("b", 2, 4) > score("a", 2, 1));
        assert!(score("a", 2, 4) > score("b", 2, 4));
    }
}
