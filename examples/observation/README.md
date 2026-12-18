# Monitor integration fixture

The Monitor and Node observer require an HTTPS policy service that implements the observation contract. The integration fixture supplies this service for testing. The standard VMOtter controller cannot yet enroll an observer or issue the required policies and tokens.

Build both executables with `cargo build --locked -p vmotter-monitor --bins`. Run the fixture with a disposable local ClickHouse instance.

```sh
VMOTTER_TEST_CLICKHOUSE=http://127.0.0.1:18123 \
VMOTTER_TEST_NODE=target/debug/vmotter-node-observer \
python3 crates/vmotter-monitor/tests/runtime.py
```

The fixture creates temporary certificates and ClickHouse accounts, exercises both listeners, then removes the temporary database and accounts. The test ClickHouse account needs permission to create and drop users and databases on the disposable instance.

The Debian package builder uses a Linux binary built for the build host's architecture. Run it on a Debian-compatible build host with `dpkg-deb` and `readelf`.

```sh
sh packaging/debian/build-monitor.sh 0.1.0-1 target/debug/vmotter-monitor ./packages
sh packaging/debian/build-monitor.sh 0.1.0-1 target/debug/vmotter-node-observer ./packages node
```

The example JSON files show the configuration layout. Install the operator-owned files at `/etc/vmotter/monitor/monitor.json` and `/etc/vmotter/node/observation.json`. Each service user needs read access to its own credentials. The packages skip service activation until configuration and certificate provisioning are complete. Monitor expects the metric schema from `crates/vmotter-monitor/sql/metrics_v1.sql` and separate ClickHouse users with SELECT and INSERT grants. Apply the schema with an administrative account before testing readiness.

The query listener is loopback-only. The Nginx example forwards only the public query prefix and strips the browser session cookie. Use the management listener directly over mTLS on a private network.
