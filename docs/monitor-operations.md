# Single-region Monitor operations

Install `vmotter-master`, `vmotter-node`, `vmotter-edge` and `vmotter-monitor` on the machines providing those roles. Install multiple roles on one host if needed. APT installs the matching shared CLI package. A new Node still needs an authorized SSH account with system libvirt access, a KVM network, images and a worker entry on the Master. Point its worker binary at `/usr/bin/vmotter`. Retain the existing worker name during an upgrade. The packaged observer runs independently of the worker CLI.

Configure each role before enabling its unit. For an existing Master using `vmotter.service`, prepare and validate the new settings, stop and disable the legacy unit during the cutover, and then enable `vmotter-master.service`. The packaged unit skips startup while the legacy service is active. Keep the legacy unit and configuration available for rollback.

## Management LAN and certificates

Keep public web traffic on the existing web ingress. Allow the registered Node and Edge addresses to reach Master policy and Monitor ingestion on TCP 9444 and 9443. Bind the LAN relay to the management address and the second relay to the controller's management NIC if the services listen on loopback. Restrict both relays to explicit upstream source addresses. Keep the query listener separate. Use internal DNS names present in the server certificate SANs and distribute the new trust chain before changing DNS or origins.

Set `monitor_origins` to the published Monitor HTTPS origins. For regional routing, set `monitor_locations` to an object keyed by every origin with `region_id` and `zone_id` matching Master inventory. Each sender needs a registered host site. The lease lists its zone first, followed by other origins in its region. List order is preserved within each group. Omitting the object preserves global origin order.

Enroll a role once with `vmotter-observation-identity enroll`. Keep the combined PEM and the renewal configuration in administrator-controlled directories. Establish read access for the collector at enrollment and preserve it on renewal. For each identity, create a root-owned file such as `/etc/vmotter/observation-renew/node.json` with these keys.

```json
{
  "origin": "https://master.internal.example:9444",
  "ca": "/etc/vmotter/node/master-ca.pem",
  "client_ca": "/etc/vmotter/node/observer-ca.pem",
  "identity": "/etc/vmotter/node/observer.pem"
}
```

Enable `vmotter-observation-renew@node.timer` and check its paired service journal. Use a separate instance for each identity. Active Node and Monitor clients reload their credentials. Expired credentials require a new authorized enrollment. Test each role's renewal and revocation before increasing collection.

## VM metrics and history

Once Node collection and Monitor ingestion are ready, set `observation_master.collect_instance_metrics` to `true` in the Master configuration to enable default VM metrics collection for the installation. Master registers policy for existing and newly provisioned VMs on registered Nodes. Explicit per-VM policies take precedence. Turning off the installation setting stops default enrollment. Use the per-VM policy API to revoke collection for an already enrolled VM.

The VM dashboard reads the most recent stored samples and history from Monitor. It displays an unavailable state when Monitor access is disabled and waits for the first stored sample after enrollment. Verify that samples arrive in ClickHouse before treating the rollout as complete.

## Stored logs, events and traffic

Enable the Monitor log and journal modules before switching the dashboard. Configure the Node serial helper and enrolled Master and Edge service observer timers for the relevant hosts. The timers and Node processes run independently of dashboard requests. Monitor stores classified VM and service diagnostics in ClickHouse. Raw VM console text remains subject to the separate installation and per-VM policies.

Set `observation_master.collect_instance_logs` alongside `collect_instance_metrics` to enable classified serial diagnostics for newly enrolled VM policies. Use the per-VM policy API for existing policies. Enable `observation_master.collect_balancer_traffic` to enroll load balancers without a traffic policy. The existing Edge minute archive is replicated through the Master journal. A balancer can instead use direct Edge ingestion with the registered Edge identities and its explicit traffic policy. Verify a closed minute in ClickHouse for each active path before switching the dashboard.

Master publishes VM lifecycle events, installation audits and fleet registration events through its transaction journal. Fleet history backfills the preceding year during migration and uses a dedicated Monitor query authorized for installation operators and viewers. Wait for the Monitor journal checkpoint to catch up before testing fleet search and page navigation. Recent logs and traffic update from stored data at bounded intervals. Explicit disabled policies and missing stored samples remain visible in the dashboard.

## Physical host, VKS and Edge history

The Admin dashboard reads 1-, 6- and 24-hour windows from Monitor's installation history endpoint using an installation Metrics grant. Node observers continue to write physical host metrics to ClickHouse. Master adds VKS node samples from its scheduled cluster collector and applied Edge meter reports to the journal. Monitor reads that journal into ClickHouse. VKS history can be filtered by cluster, master or worker, and individual node.

The combined view shows physical hosts and VKS nodes on the same interval with separate aggregates. Each aggregate sums network rates and weights CPU and memory utilization by the capacity of sources reporting for that interval. Edge rates use counter deltas between stored samples from the same meter window. Missing samples leave gaps in the chart.

The Admin overview shows current capacity, collection status and recent host changes. Resources opens metric history. Networking contains Edge history, configured communication paths and VPC evidence. Events and logs contains host changes, service diagnostics and authorized audit history. Inventory lists installation roles and Nodes. Storage and recovery shows ClickHouse usage and backup verification. The overview reads only the summaries it displays, and the detail pages load when opened.

For an existing ClickHouse installation, apply the packaged `journal_installation_metrics.sql` against the telemetry database before enabling the new writers. Upgrade Monitor before Master, then publish the dashboard after the journal checkpoint advances. Confirm recent samples for all active collection paths before handing off. Existing physical samples are queryable immediately. Edge meter and VKS history starts when the new collectors publish. Keep the updated Monitor consumer running during a Master rollback so it can read any queued installation metrics.

## Backups and recovery

Use an independently recoverable repository outside the control and database hosts. Test credentials and retention from a separate restore environment. Separate expiration and recovery privileges from the scheduled backup account. Document the backup destination's independent retention or deletion protection. Record WAL lag and ClickHouse backup start and finish times independently.

- **PostgreSQL.** Install pgBackRest on the PostgreSQL host and configure stanza `vmotter` in `/etc/pgbackrest/conf.d/vmotter.conf`. Configure an independent repository, enable `archive_mode`, and use `archive_command = 'pgbackrest --stanza=vmotter archive-push %p'` with an archive timeout below the agreed recovery target. Run `stanza-create` and `check` as the PostgreSQL OS user before enabling `vmotter-postgres-backup.timer`. Follow the [pgBackRest guide](https://pgbackrest.org/user-guide.html) to restore into an empty cluster with `--type=time --target=<timestamp>`. Keep Master and all external ingress disconnected until account and certificate revocation state is reconciled against current records and old sessions are invalidated.
- **ClickHouse.** Configure a [native backup disk](https://clickhouse.com/docs/operations/backup) backed by the independent repository and allow it for backup operations. Install the ClickHouse client in the Monitor package host. Configure `/etc/vmotter/backup/clickhouse.json` with `client_config` (path to the ClickHouse client settings protected for the service account), `database`, `disk` and `state_directory` (default unit uses `/var/lib/vmotter/backup`). Run `vmotter-clickhouse-backup.service` first, then enable its hourly timer. The first backup of each UTC day is full and later backups reference that full backup. Protect the daily base as long as any incremental depends on it. The telemetry bundle excludes the serial log table.
- **ClickHouse restore.** From an isolated host with the restore credentials, run `/usr/lib/vmotter/monitor-backup restore --config <restore-config> --backup <backup-id> --target vmotter_restore_rehearsal`. The source database name in the configuration must match the backup. The command creates a fresh database. Compare event IDs, counts and traffic totals with the expected recovery point before enabling queries.
- **Admin status.** Publish the bounded JSON reports atomically under `/etc/vmotter/backup-status`, readable by Master. Copy `clickhouse.json` from the ClickHouse backup state directory and `postgres.json` from `/var/lib/vmotter/postgres-backup`. Publish `restore.json` after a restore exercise with `status` (`ok` or `failed`), ISO timestamp `tested_at`, optional `recovery_point_at`, and optional `elapsed_seconds`. Base backup completion by itself cannot establish the latest PostgreSQL recovery point.

Record the source timestamp, restore start and finish, and access checks. Verify failed backups and missing incremental bases trigger an alert. Run a shadow comparison on one authorized VM and one LB after restoration and LAN tests pass. Compare event IDs, missing samples, timing and traffic totals. Keep an earlier deployable configuration and replay state before broadening the rollout.
