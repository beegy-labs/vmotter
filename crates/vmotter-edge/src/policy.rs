use super::{
    Config, KUBERNETES_API_PORT, MAX_BALANCER_TARGETS, MAX_ROUTES, Policy, RouteValidity, traffic, valid_hostname,
};
use anyhow::{Result, ensure};
use std::collections::BTreeSet;
use std::net::SocketAddrV4;

impl Policy {
    // Local listeners revalidate only the routes they serve. The reconciler
    // checks cross-protocol conflicts on the full snapshot before publishing.
    pub(super) fn with_subnets_from(mut self, snapshot: &Policy) -> Self {
        self.target_subnets = self.targets()
            .filter_map(|target| snapshot.target_subnets.get(&target).map(|id| (target, *id)))
            .collect();
        self
    }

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
        self.http
            .iter()
            .map(|route| route.target)
            .chain(self.tcp.iter().map(|route| route.target))
            .chain(self.ssh_tls.iter().map(|route| route.target))
            .chain(self.kubernetes_tls.iter().map(|route| route.target))
            .chain(self.web_aliases.iter().map(|route| route.target))
            .chain(
                self.load_balancers
                    .iter()
                    .flat_map(|pool| pool.targets.iter().copied()),
            )
    }

    pub(super) fn public_http_hosts(&self) -> impl Iterator<Item = &str> {
        self.http.iter().map(|route| route.hostname.as_str()).chain(
            self.load_balancers.iter().filter(|pool| pool.public).map(|pool| pool.hostname.as_str())
        )
    }

    pub(super) fn validate(&self, config: &Config) -> Result<()> {
        super::gateway::validate(config, self)?;
        ensure!(
            self.http.len()
                + self.tcp.len()
                + self.load_balancers.len()
                + self.ssh_tls.len()
                + self.kubernetes_tls.len()
                + self.web_aliases.len()
                <= MAX_ROUTES,
            "too many edge routes"
        );
        let sockets: BTreeSet<_> = self.targets().collect();
        let drains: BTreeSet<_> = self.kubernetes_drains.values().copied().collect();
        ensure!(
            drains.len() == self.kubernetes_drains.len()
                && drains.len() <= MAX_ROUTES
                && drains.iter().all(|target| {
                    target.port() == KUBERNETES_API_PORT
                        && config.kubernetes_tls.as_ref().is_some_and(|api| {
                            api.upstreams.contains(target.ip())
                        })
                        && !sockets.contains(target)
                }),
            "invalid Kubernetes API drain target"
        );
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
        let mut alias_identities = std::collections::BTreeMap::new();
        let mut alias_targets = BTreeSet::new();
        for route in &self.web_aliases {
            let identity = (route.route_uid, route.cluster_generation, route.route_generation);
            let same_owner = match alias_identities.insert(&route.hostname, identity) {
                Some(previous) => previous == identity,
                None => hostnames.insert(&route.hostname),
            };
            ensure!(config.web_aliases
                && valid_hostname(&route.hostname) && route.hostname.contains('.')
                && same_owner
                && alias_targets.insert((&route.hostname, route.target))
                && !route.route_uid.is_nil() && !route.port_id.is_nil()
                && !route.vm_id.is_nil() && !route.node_uid.is_nil()
                && route.cluster_generation>0 && route.route_generation>0
                && (30000..=32767).contains(&route.target.port())
                && self.target_subnets.contains_key(&route.target)
                && self.allows_target(config,route.target)
                && route.validity.valid(), "invalid or conflicting VKS web alias");
        }
        let mut kubernetes_hosts = BTreeSet::new();
        for route in &self.kubernetes_tls {
            ensure!(
                config.kubernetes_tls.as_ref().is_some_and(|api| {
                    route
                        .hostname
                        .strip_suffix(&format!(".{}", api.suffix))
                        .and_then(|label| label.strip_prefix("vks-"))
                        .is_some_and(|id| {
                            id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                        && api.upstreams.contains(route.target.ip())
                }) && valid_hostname(&route.hostname)
                    && route.hostname == route.hostname.to_ascii_lowercase()
                    && route.target.port() == KUBERNETES_API_PORT
                    && route.validity.valid()
                    && kubernetes_hosts.insert(&route.hostname),
                "invalid managed Kubernetes TLS route"
            );
        }
        if let Some(api) = &config.kubernetes_tls {
            ensure!(
                hostnames.iter().all(|host| !api.reserves(host))
                    && private_hostnames.iter().all(|host| !api.reserves(host)),
                "web hostname is inside the managed Kubernetes API suffix"
            );
        }
        let mut bindings = BTreeSet::new();
        for tcp in &self.tcp {
            ensure!(
                tcp.public.port() != 0
                    && !(config.kubernetes_tls.is_some() && tcp.public.port() == KUBERNETES_API_PORT)
                    && !(config.ssh_version_listen.is_some() && tcp.public.port() == 22)
                    && !(config.web_aliases && [super::web_alias::LEGACY_PORT,super::web_alias::PROXY_PORT]
                        .contains(&tcp.public.port()))
                    && config.public_addresses.contains(tcp.public.ip())
                    && config.https.as_ref().is_none_or(|tls| {
                        tls.listen.port() != tcp.public.port()
                            || (!tls.listen.ip().is_unspecified() && tls.listen.ip() != tcp.public.ip())
                    })
                    && config.ssh_tls.as_ref().is_none_or(|tls| {
                        tls.listen.port() != tcp.public.port()
                            || (!tls.listen.ip().is_unspecified() && tls.listen.ip() != tcp.public.ip())
                    })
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
                (config.ssh_tls.is_some() || config.ssh_version_listen.is_some())
                    && config.allows_hostname(&route.hostname)
                    && route.hostname == route.hostname.to_ascii_lowercase()
                    && route.validity.valid()
                    && route.target.port() == 22
                    && self.allows_target(config, route.target)
                    && ssh_hosts.insert(&route.hostname),
                "invalid public SSH forwarding route"
            );
        }
        Ok(())
    }

    pub(super) fn nginx(&self, config: &Config) -> String {
        // A 253-byte DNS name plus nginx hash metadata must fit in one
        // bucket for server_name and both HTTP and stream SNI maps.
        let mut result = format!(
            "user www-data;\npid /run/vmotter-edge-nginx.pid;\nevents {{ worker_connections 256; }}\nhttp {{\n  server_names_hash_bucket_size 512;\n  map_hash_bucket_size 512;\n  log_format vmotter_traffic '$server_name $request_length $bytes_sent $status';\n  server {{ listen {} default_server; return 404; }}\n",
            config.listen
        );
        let (public_tls, require_sni) = if let Some(tls) = &config.https {
            let web_listen = if config.web_aliases {
                format!("127.0.0.1:{} ssl proxy_protocol", super::web_alias::LEGACY_PORT)
            } else {
                format!("{} ssl", tls.listen)
            };
            if config.web_aliases {
                result.push_str("  set_real_ip_from 127.0.0.1; real_ip_header proxy_protocol;\n");
            }
            result.push_str(&format!(
                "  ssl_certificate {}; ssl_certificate_key {}; ssl_protocols TLSv1.2 TLSv1.3;\n  map $https $vmotter_tls_host {{ default $host; on $vmotter_https_name; }}\n  server {{ listen {} default_server; return 404; }}\n",
                tls.certificate.display(), tls.key.display(), web_listen,
            ));
            result.push_str("  map $ssl_server_name $vmotter_https_name { default \"\";");
            for name in self.public_http_hosts() {
                result.push_str(&format!(" {name} {name};"));
            }
            result.push_str(" }\n");
            (
                format!("listen {web_listen}; "),
                "if ($host != $vmotter_tls_host) { return 421; } ",
            )
        } else {
            (String::new(), "")
        };
        if let Some(listener) = &config.private_listener {
            result.push_str(&format!(
                "  server {{ listen {} default_server; return 404; }}\n",
                listener.listen
            ));
        }
        for route in &self.http {
            result.push_str(&format!(
                "  server {{ listen {}; {public_tls}server_name {}; {require_sni}location / {{ proxy_set_header Host $host; proxy_pass http://{}; }} }}\n",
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
                let (tls, sni) = if private { ("", "") } else { (public_tls.as_str(), require_sni) };
                let managed = pool.targets.first()
                    .and_then(|target| self.target_subnets.get(target))
                    .and_then(|id| config.managed_subnets.get(id));
                let access = if !private {
                    String::new()
                } else if let Some(subnet) = managed {
                    let mut rules = config.managed_subnets.values()
                        .filter(|other| other.vpc == subnet.vpc)
                        .map(|other| format!("allow {}/{}; ", other.network, other.prefix))
                        .collect::<String>();
                    rules.push_str("deny all; ");
                    rules
                } else if !listen.ip().is_loopback() {
                    format!("allow {}/{}; deny all; ", config.guest_subnet, config.guest_prefix)
                } else {
                    String::new()
                };
                let log = format!(
                    "access_log syslog:server=unix:/dev/log,tag={},severity=info,nohostname {log_format};",
                    traffic::JOURNAL_TAG
                );
                if pool.targets.is_empty() {
                    result.push_str(&format!(
                        "  server {{ listen {listen}; {tls}server_name {hostname}; {log} {sni}return 503; }}\n"
                    ));
                } else {
                    result.push_str(&format!(
                        "  server {{ listen {listen}; {tls}server_name {hostname}; {log} {sni}{guard}location / {{ {access}{upstream_protocol}proxy_set_header Host $host; proxy_connect_timeout 2s; proxy_next_upstream error timeout http_502 http_503 http_504; proxy_pass http://{upstream}; }} }}\n"
                    ));
                }
            }
        }
        result.push_str("}\n");
        if config.kubernetes.is_some()
            || config.ssh_tls.is_some()
            || config.kubernetes_tls.is_some()
            || config.web_aliases
        {
            result.insert_str(
                0,
                "load_module /usr/lib/nginx/modules/ngx_stream_module.so;\n",
            );
            result.push_str("stream {\n  map_hash_bucket_size 512;\n");
            if config.web_aliases && let Some(tls) = &config.https {
                let legacy = super::web_alias::LEGACY_PORT;
                let alias = super::web_alias::PROXY_PORT;
                result.push_str(&format!("  map $ssl_preread_server_name $vmotter_web {{ default 127.0.0.1:{legacy};\n"));
                for hostname in self.web_aliases.iter().map(|route| &route.hostname).collect::<BTreeSet<_>>() {
                    result.push_str(&format!("    {hostname} 127.0.0.1:{alias};\n"));
                }
                result.push_str(&format!("  }}\n  server {{ listen {}; ssl_preread on; preread_timeout 5s; proxy_protocol on; proxy_connect_timeout 5s; proxy_pass $vmotter_web; }}\n",tls.listen));
            }

            let shared_kubernetes = config.kubernetes.as_ref().filter(|proxy| {
                config.kubernetes_tls.is_some() && proxy.listen.port() == KUBERNETES_API_PORT
            });
            if let Some(proxy) = &config.kubernetes
                && shared_kubernetes.is_none()
            {
                result.push_str(&format!(
                    "  server {{ listen {}; proxy_connect_timeout 6s; proxy_timeout 1h; proxy_pass {}:6443; }}\n",
                    proxy.listen, proxy.upstream
                ));
            }
            if config.kubernetes_tls.is_some() {
                if let Some(proxy) = shared_kubernetes {
                    result.push_str(&format!(
                        "  upstream vmotter_legacy_kube {{ server {}:{KUBERNETES_API_PORT}; }}\n",
                        proxy.upstream
                    ));
                }
                let fallback = if config.external_https_fallback.is_some() && shared_kubernetes.is_some() {
                    "vmotter_legacy_kube"
                } else {
                    "\"\""
                };
                result.push_str(&format!("  map \"$ssl_preread_server_name:$msec\" $vmotter_tls_target {{ default {fallback};\n"));
                if let Some(proxy) = shared_kubernetes {
                    let host = proxy.server_name.as_deref().unwrap_or_default().replace('.', "[.]");
                    result.push_str(&format!(
                        "    ~*^{host}: vmotter_legacy_kube;\n"
                    ));
                }
                for route in &self.kubernetes_tls {
                    let host = route.hostname.replace('.', "[.]");
                    let seconds = (route.validity.from..route.validity.until)
                        .map(|second| second.to_string())
                        .collect::<Vec<_>>()
                        .join("|");
                    result.push_str(&format!(
                        "    ~*^{host}:({seconds})[.][0-9][0-9][0-9]$ {};\n",
                        route.target
                    ));
                }
                if fallback == "vmotter_legacy_kube" && let Some(api) = &config.kubernetes_tls {
                    let suffix = api.suffix.replace('.', "[.]");
                    result.push_str(&format!("    ~*^(?:[^:]+[.])?{suffix}: \"\";\n"));
                }
                let listen = shared_kubernetes.map_or(
                    SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, KUBERNETES_API_PORT),
                    |proxy| proxy.listen,
                );
                result.push_str(&format!("  }}\n  server {{ listen {listen}; ssl_preread on; preread_timeout 8s; proxy_connect_timeout 6s; proxy_timeout 1h; proxy_pass $vmotter_tls_target; }}\n"));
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
                        // br_netfilter sees a second, bridged traversal after the
                        // Edge output check. Only the gateway may use this path.
                        if hook == "forward" && let Some(zone) = subnet.worker_bridge_zone {
                            result.push_str(&format!(
                                "    iifname \"vmo_{zone}\" oifname \"vmo_{zone}\" ct zone {zone} ct direction original ip saddr {} ip daddr {} tcp dport {} accept\n",
                                subnet.gateway(), socket.ip(), socket.port()
                            ));
                        }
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
        if !self.kubernetes_drains.is_empty() {
            result.push_str("  chain kubernetes_drain { type filter hook output priority filter; policy accept;\n");
            for target in self.kubernetes_drains.values() {
                result.push_str(&format!(
                    "    ip daddr {} tcp dport {} tcp flags & (fin | syn | rst | ack) == syn reject with tcp reset\n",
                    target.ip(),
                    target.port()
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
