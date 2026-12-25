# VMOtter Monitor

Master owns placement, authorization, enrollment and the audit journal. Node collects approved samples and diagnostics on its own host. Monitor accepts observations over mTLS and serves scoped queries with its own ClickHouse accounts.

## Build and install

Build the dashboard and Linux binaries on the target Debian architecture. Build from tracked source to avoid copying local assets into the dashboard.

```sh
cargo build --locked --release -p vmotter -p vmotter-monitor --bins
sh packaging/debian/build-control.sh 0.1.0-1 target/release/vmotter apps/dashboard/dist ./packages
sh packaging/debian/build-monitor.sh 0.1.0-1 target/release/vmotter-monitor ./packages
sh packaging/debian/build-monitor.sh 0.1.0-1 target/release/vmotter-node-observer ./packages node
sh packaging/debian/build-apt-repo.sh ./apt-repo "$SIGNING_FINGERPRINT" ./packages/*.deb
```

The repository builder needs `apt-ftparchive` and a GPG signing key. Distribute its public key through a trusted channel and configure APT with `signed-by`. The packages can be installed together or separately.

```sh
apt-get install vmotter-master vmotter-monitor
apt-get install vmotter-node
apt-get install vmotter-edge
apt-get install vmotter-cli
```

## Configure Master and Monitor

- Use [master.json](master.json) as a settings example. Master reads `/etc/vmotter/master/config.json` and an operator-owned `/etc/vmotter/master/environment` containing `VMOTTER_DATABASE_URL` and `VMOTTER_ADMIN_TOKEN`. Master uses a PostgreSQL Unix socket. Give its service account access to a dedicated PostgreSQL database and its own SSH credentials as required.
- Keep management listener settings on the private network. Provision a management HTTPS server certificate for Master and one for each Monitor. Configure an enrollment signing CA trusted by the private mTLS listeners. Store the Ed25519 token signing key in PKCS#8 DER format. Set Monitor's issuer and installation UUID to match Master. The installation UUID is the singleton ID in PostgreSQL `vmotter.fleet_installation`.
- Create separate ClickHouse accounts for Monitor SELECT and INSERT. Apply `clickhouse/metrics_v1.sql`, `clickhouse/journal_v1.sql` and `clickhouse/logs_v1.sql` for the features you enable. From the repository root, run `scripts/extract-sql.sh clickhouse/metrics_v1.sql | clickhouse-client --multiquery` to apply a section. Set `runtime.journal` and `runtime.logs` in [monitor.json](monitor.json) after granting the corresponding permissions. An optional `runtime.legacy_reader` reads older VM history only for a recorded interval with a known owner and VM ID.
- The [Nginx example](nginx-monitor.conf) forwards the public query prefix and strips the browser session cookie. Keep the Monitor query listener on loopback. Use HTTPS for the dashboard and do not forward the ingest listener through the dashboard proxy.

## Enroll and renew observers

Use the Master administrator API to create a registration for an existing fleet host and the `node`, `monitor`, `master` or `edge` role. A Node registration may explicitly enable host counters. Supply the registration UUID and one-time token to the local enrollment helper. The token is read from standard input. The helper generates a private key locally and writes the combined client certificate and key atomically.

```sh
vmotter-observation-identity enroll --origin https://master.example.test:9444 \
  --ca /etc/vmotter/monitor/management-ca.crt \
  --client-ca /etc/vmotter/monitor/client-ca.crt \
  --registration-id "$REGISTRATION_ID" \
  --identity /var/lib/vmotter/monitor/master-client.pem
```

Use `renew` with the same origin, CA paths and identity path before expiration. Omit `--client-ca` when the same CA signs both the Master server certificate and observer client certificates. The clients reload the renewed identity. Retrying a request whose response was lost reuses the pending local CSR. Revoke a service registration through the administrator API when removing the service.

Install [node.json](node.json) as `/etc/vmotter/node/observation.json`. For optional console diagnostics, add a `serial_logs` object with an absolute `helper` path to `/usr/lib/vmotter/collect-node-logs.py` and the guest `log_root`. Give the Node service user read access only to the intended serial source files. Enable console diagnostics per VM in Master. Original console text is opt-in, is filtered before storage and requires a committed Master access approval to view or export.

To collect installation service metrics and classified service diagnostics, enroll a `master` or `edge` service identity. Put the enrollment output at `/etc/vmotter/service-observers/master.identity` or `edge.identity`, the trusted CA at the corresponding `.ca` path, and the Master origin in the associated `.json` file under `master_origin`. The packaged `vmotter-observation-service@.timer` runs only for the configured instance. The service uses its registered unit name and emits diagnostic codes. Edge also queues closed-minute traffic fragments tagged with the stable load balancer ID. Enable direct Edge collection in the load balancer observation policy after the relevant Edge identities have been enrolled. Sources without a reported fragment are shown as missing observations.

## Validate an isolated installation

```sh
VMOTTER_TEST_CLICKHOUSE=http://127.0.0.1:18123 \
VMOTTER_TEST_NODE=target/debug/vmotter-node-observer \
python3 crates/vmotter-monitor/tests/runtime.py
```

The fixture uses disposable ClickHouse databases and users. Run `master_runtime.py` with an empty, disposable PostgreSQL database on a Unix socket to exercise product Master. Set `VMOTTER_TEST_SCALE=1` to add two Monitor replicas. The fixture uses synthetic producers.

Use VM and load balancer observation policies to switch from legacy to shadow and then Monitor. Shadow keeps legacy queries while collecting into the new tables. Compare the same authorized history window and retain the measured differences before switching. The CLI can compare legacy raw samples with a Monitor bucket response locally.

```sh
vmotter monitor-compare --legacy legacy.json --monitor monitor.json \
  --from-ms "$WINDOW_START_MS" --to-ms "$WINDOW_END_MS"
```

For a Monitor query origin using an installation CA, pass its PEM certificate
with `vmotter monitor-metrics --ca-certificate /etc/vmotter/monitor-ca.pem`.
The command reads the scoped access token from standard input.
