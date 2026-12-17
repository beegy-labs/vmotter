use super::{
    Config, MAX_BALANCER_TARGETS, MAX_ROUTES, Policy, RouteValidity, traffic, valid_hostname,
};
use anyhow::{Result, ensure};
use std::collections::BTreeSet;
use std::net::SocketAddrV4;

impl Policy {
    fn allows_target(&self, config: &Config, target: SocketAddrV4) -> bool {
        match self.target_subnets.get(&target) {
            None => config.allows_guest(target),
            Some(id) => {
                target.port() != 0
                    && config
                        .managed_subnets
                        .get(id)
                        .is_some_and(|subnet| subnet.contains_host(*target.ip()))
            }
        }
    }

    pub fn targets(&self) -> impl Iterator<Item = SocketAddrV4> + '_ {
        self
            .http
            .iter()
            .map(|route| route.target)
            .chain(self.tcp.iter().map(|route| route.target))
            .chain(self.ssh_tls.iter().map(|route| route.target))
            .chain(
                self.load_balancers
                    .iter()
                    .flat_map(|pool| pool.targets.iter().copied()),
            )
    }

    pub(super) fn validate(&self, config: &Config) -> Result<()> {
        super::gateway::validate(config, self)?;
        ensure!(
            self.http.len() + self.tcp.len() + self.load_balancers.len() + self.ssh_tls.len()
                <= MAX_ROUTES,
            "too many edge routes"
        );
        let sockets: BTreeSet<_> = self.targets().collect();
        ensure!(
            self.target_subnets
                .keys()
                .all(|target| sockets.contains(target)),
            "managed subnet approvals must refer to targets in the policy"
        );
        ensure!(
            self.withdrawals.iter().all(|entry| sockets.iter().all(|target| *target.ip() != entry.address)),
            "a withdrawn address still has a published route"
        );
        ensure!(
            self.gateway_drains.iter().all(|entry| sockets.iter().all(|target| *target.ip() != entry.address)),
            "a draining Gateway address still has a published route"
        );
        let mut hostnames = BTreeSet::new();
        let mut private_hostnames = BTreeSet::new();
        for http in &self.http {
            ensure!(
                config.allows_hostname(&http.hostname)
                    && hostnames.insert(&http.hostname)
                    && self.allows_target(config, http.target),
                "invalid or duplicate HTTP route for {}",
                http.hostname
            );
        }
        for pool in &self.load_balancers {
            let mut sockets = BTreeSet::new();
            let scopes: BTreeSet<_> = pool
                .targets
                .iter()
                .map(|target| {
                    self.target_subnets
                        .get(target)
                        .and_then(|id| config.managed_subnets.get(id))
                        .map(|subnet| subnet.vpc)
                })
                .collect();
            ensure!(
                config.allows_hostname(&pool.hostname)
                    && pool.validity.as_ref().is_none_or(RouteValidity::valid)
                    && hostnames.insert(&pool.hostname)
                    && (pool.public || pool.private_hostname.is_some())
                    && pool.private_hostname.as_ref().is_none_or(|hostname| {
                        config.private_listener.as_ref().is_some_and(|listener| {
                            valid_hostname(hostname)
                                && hostname.ends_with(&format!(".{}", listener.suffix))
                                && private_hostnames.insert(hostname)
                        })
                    })
                    && pool.targets.len() <= MAX_BALANCER_TARGETS
                    && scopes.len() <= 1
                    && pool.targets.iter().all(
                        |target| self.allows_target(config, *target) && sockets.insert(*target)
                    ),
                "invalid or duplicate HTTP load balancer for {}",
                pool.hostname
            );
        }
        let mut bindings = BTreeSet::new();
        for tcp in &self.tcp {
            ensure!(
                tcp.public.port() != 0
                    && config.public_addresses.contains(tcp.public.ip())
                    && config.ssh_ports.is_none_or(|[start, end]| {
                        tcp.target.port() == 22 && (start..=end).contains(&tcp.public.port())
                    })
                    && bindings.insert(tcp.public)
                    && self.allows_target(config, tcp.target),
                "invalid or duplicate TCP route for {}",
                tcp.public
            );
        }
        let mut ssh_hosts = BTreeSet::new();
        for route in &self.ssh_tls {
            ensure!(
                config.ssh_tls.is_some()
                    && config.allows_hostname(&route.hostname)
                    && route.hostname == route.hostname.to_ascii_lowercase()
                    && route.validity.valid()
                    && route.target.port() == 22
                    && self.allows_target(config, route.target)
                    && ssh_hosts.insert(&route.hostname),
                "invalid SSH over TLS forwarding route"
            );
        }
        Ok(())
    }

    pub(super) fn nginx(&self, config: &Config) -> String {
        let mut result = format!(
            "user www-data;\npid /run/vmotter-edge-nginx.pid;\nevents {{ worker_connections 256; }}\nhttp {{\n  log_format vmotter_traffic '$server_name $request_length $bytes_sent $status';\n  server {{ listen {} default_server; return 404; }}\n",
            config.listen
        );
        if let Some(listener) = &config.private_listener {
            result.push_str(&format!(
                "  server {{ listen {} default_server; return 404; }}\n",
                listener.listen
            ));
        }
        for route in &self.http {
            result.push_str(&format!(
                "  server {{ listen {}; server_name {}; location / {{ proxy_set_header Host $host; proxy_pass http://{}; }} }}\n",
                config.listen, route.hostname, route.target
            ));
        }
        for (index, pool) in self.load_balancers.iter().enumerate() {
            let upstream_protocol = if pool.validity.is_some() {
                "proxy_http_version 1.1; "
            } else {
                ""
            };
            let guard = pool
                .validity
                .as_ref()
                .filter(|_| !pool.targets.is_empty())
                .map(|validity| validity.nginx_guard(index, &mut result))
                .unwrap_or_default();
            let upstream = format!("vmotter_pool_{index}");
            if !pool.targets.is_empty() {
                result.push_str(&format!(
                    "  upstream {upstream} {{\n    zone {upstream} 64k;\n"
                ));
                for target in &pool.targets {
                    result.push_str(&format!(
                        "    server {target} max_fails=1 fail_timeout=10s;\n"
                    ));
                }
                result.push_str("  }\n");
            }
            let log_format = if let Some(id) = pool.resource_id {
                let name = format!("vmotter_traffic_{index}");
                result.push_str(&format!(
                    "  log_format {name} '$server_name $request_length $bytes_sent $status {id}';\n"
                ));
                name
            } else {
                "vmotter_traffic".to_owned()
            };
            let private = config
                .private_listener
                .as_ref()
                .zip(pool.private_hostname.as_deref())
                .map(|(listener, hostname)| (listener.listen, hostname, true));
            let public = pool
                .public
                .then_some((config.listen, pool.hostname.as_str(), false));
            for (listen, hostname, private) in public.into_iter().chain(private) {
                let access = if private && !listen.ip().is_loopback() {
                    if let Some(subnet) = pool
                        .targets
                        .first()
                        .and_then(|target| self.target_subnets.get(target))
                        .and_then(|id| config.managed_subnets.get(id))
                    {
                        let mut rules = config
                            .managed_subnets
                            .values()
                            .filter(|other| other.vpc == subnet.vpc)
                            .map(|other| format!("allow {}/{}; ", other.network, other.prefix))
                            .collect::<String>();
                        rules.push_str("deny all; ");
                        rules
                    } else {
                        format!(
                            "allow {}/{}; deny all; ",
                            config.guest_subnet, config.guest_prefix
                        )
                    }
                } else {
                    String::new()
                };
                let log = format!(
                    "access_log syslog:server=unix:/dev/log,tag={},severity=info,nohostname {log_format};",
                    traffic::JOURNAL_TAG
                );
                if pool.targets.is_empty() {
                    result.push_str(&format!(
                        "  server {{ listen {listen}; server_name {hostname}; {log} return 503; }}\n"
                    ));
                } else {
                    result.push_str(&format!(
                        "  server {{ listen {listen}; server_name {hostname}; {log} {guard}location / {{ {access}{upstream_protocol}proxy_set_header Host $host; proxy_connect_timeout 2s; proxy_next_upstream error timeout http_502 http_503 http_504; proxy_pass http://{upstream}; }} }}\n"
                    ));
                }
            }
        }
        result.push_str("}\n");
        if config.kubernetes.is_some() || config.ssh_tls.is_some() {
            result.insert_str(
                0,
                "load_module /usr/lib/nginx/modules/ngx_stream_module.so;\n",
            );
            result.push_str("stream {\n");
            if let Some(proxy) = &config.kubernetes {
                result.push_str(&format!(
                    "  server {{ listen {}; proxy_connect_timeout 6s; proxy_timeout 1h; proxy_pass {}:6443; }}\n",
                    proxy.listen, proxy.upstream
                ));
            }
            if let Some(ssh) = &config.ssh_tls {
                result.push_str(
                    "  map \"$ssl_server_name:$msec\" $vmotter_ssh_target { default \"\";\n",
                );
                for route in &self.ssh_tls {
                    let host = route.hostname.replace('.', "[.]");
                    let seconds = (route.validity.from..route.validity.until)
                        .map(|second| second.to_string())
                        .collect::<Vec<_>>()
                        .join("|");
                    result.push_str(&format!(
                        "    ~^{host}:({seconds})[.][0-9][0-9][0-9]$ {};\n",
                        route.target
                    ));
                }
                result.push_str(&format!("  }}\n  server {{ listen {} ssl; ssl_certificate {}; ssl_certificate_key {}; ssl_protocols TLSv1.2 TLSv1.3; proxy_connect_timeout 6s; proxy_timeout 1h; proxy_pass $vmotter_ssh_target; }}\n",
                    ssh.listen, ssh.certificate.display(), ssh.key.display()));
            }
            result.push_str("}\n");
        }
        result
    }

    pub(super) fn nftables(&self, config: &Config, start: Option<f64>) -> String {
        let mut result = String::from(
            "table ip vmotter_edge\ndelete table ip vmotter_edge\ntable ip vmotter_edge {\n  chain prerouting { type nat hook prerouting priority dstnat; policy accept;\n",
        );
        for route in &self.tcp {
            result.push_str(&format!(
                "    iifname \"{}\" ip daddr {} tcp dport {} dnat to {}\n",
                config.public_interface,
                route.public.ip(),
                route.public.port(),
                route.target
            ));
        }
        result.push_str("  }\n  chain postrouting { type nat hook postrouting priority srcnat; policy accept;\n");
        for route in &self.tcp {
            let iface = self
                .target_subnets
                .get(&route.target)
                .and_then(|id| config.managed_subnets.get(id))
                .map_or(config.guest_interface.as_str(), |subnet| {
                    subnet.interface.as_str()
                });
            result.push_str(&format!(
                "    oifname \"{}\" ct status dnat ct original ip daddr {} ct original proto-dst {} ip daddr {} masquerade\n",
                iface, route.public.ip(), route.public.port(), route.target.ip()
            ));
        }
        result.push_str("  }\n");
        if !self.target_subnets.is_empty() {
            for (name, hook) in [("managed_output", "output"), ("managed_forward", "forward")] {
                result.push_str(&format!(
                    "  chain {name} {{ type filter hook {hook} priority filter; policy accept;\n"
                ));
                for (socket, id) in &self.target_subnets {
                    if let Some(subnet) = config.managed_subnets.get(id) {
                        result.push_str(&format!(
                            "    oifname != \"{}\" ip daddr {} tcp dport {} drop\n",
                            subnet.interface,
                            socket.ip(),
                            socket.port()
                        ));
                    }
                }
                result.push_str("  }\n");
            }
        }
        if !self.gateway_drains.is_empty() {
            result.push_str("  chain gateway_drain { type filter hook output priority filter; policy accept;\n");
            for drain in &self.gateway_drains {
                let iface = &config.managed_subnets[&drain.subnet].interface;
                result.push_str(&format!(
                    "    ip daddr {} meta l4proto tcp oifname != \"{iface}\" drop\n    ip daddr {} tcp flags & (fin | syn | rst | ack) == syn reject with tcp reset\n",
                    drain.address, drain.address
                ));
            }
            result.push_str("  }\n");
        }
        if !self.withdrawals.is_empty() {
            let addresses = self.withdrawals.iter().map(|entry| entry.address.to_string())
                .collect::<Vec<_>>().join(", ");
            for hook in ["prerouting", "output"] {
                result.push_str(&format!(
                    "  chain withdrawn_{hook} {{ type filter hook {hook} priority raw; policy accept; ip saddr {{ {addresses} }} drop; ip daddr {{ {addresses} }} drop; }}\n"
                ));
            }
            // Apply after dnat as well, including entries still held by conntrack.
            result.push_str(&format!(
                "  chain withdrawn_forward {{ type filter hook forward priority -5; policy accept; ip daddr {{ {addresses} }} drop; }}\n"
            ));
        }
        if let Some(start) = start {
            result.push_str(&traffic::meter_rules(config, self, start));
        }
        result.push_str(&super::gateway::nftables(config, self));
        result.push_str("}\n");
        result
    }
}
