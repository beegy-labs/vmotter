use super::*;

pub(super) fn confirmed(policy: &Policy) -> BTreeMap<Uuid, SocketAddrV4> {
    policy
        .kubernetes_drains
        .iter()
        .filter_map(|(&operation, &target)| {
            let output = invoke(
                Command::new("/usr/bin/ss").args([
                    "-Htan4",
                    "dst",
                    &format!("{}/32", target.ip()),
                    "and",
                    "dport",
                    "=",
                    ":6443",
                ]),
                None,
            );
            match output {
                Ok(output) if has_no_live_connections(&output) => Some((operation, target)),
                Ok(_) => None,
                Err(error) => {
                    eprintln!("VMOtter Kubernetes API drain observation: {error:#}");
                    None
                }
            }
        })
        .collect()
}

fn has_no_live_connections(output: &[u8]) -> bool {
    std::str::from_utf8(output).is_ok_and(|output| {
        output.lines().all(|line| {
            matches!(line.split_whitespace().next(), None | Some("TIME-WAIT"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::has_no_live_connections;

    #[test]
    fn only_ended_connections_allow_confirmation() {
        assert!(has_no_live_connections(b""));
        assert!(has_no_live_connections(b"TIME-WAIT 0 0 10.0.0.2:1234 10.0.0.3:6443\n"));
        for state in ["ESTAB", "SYN-SENT", "FIN-WAIT-1", "CLOSE-WAIT", "unexpected"] {
            assert!(!has_no_live_connections(format!("{state} 0 0 x y\n").as_bytes()));
        }
        assert!(!has_no_live_connections(b"\xff"));
    }
}
