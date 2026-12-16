# Managed monitoring VM provisioning

The Admin Monitoring page provisions private VMs using the existing VMOtter
worker queue. Set the desired count for the default DNS region. Zero is the
default and schedules no monitoring VMs. Slot one runs the storage and gateway
image. Further slots run the gateway image. Placement prefers workers with
fewer monitoring VMs and checks available CPU, memory, and filesystem space.

Merge [the example settings](controller.fragment.json) into the controller
configuration. Enable private DNS, set a default DNS region, and register both
image aliases on eligible workers with a private libvirt network. The worker
binary must support `storage-free`. Images must have distinct aliases and
should be versioned. Keep the configured VM storage paths on filesystems with
enough room for the full VM disks and 8 GiB of headroom.

Use an Ubuntu cloud image with a Collector and ClickHouse for the storage
role, and an image with a Collector for the gateway role. The worker creates
a 24 GiB root disk and a separate 64 GiB data disk for the storage role. Provision
the persistent filesystem and mount it before ClickHouse starts. For
additional gateways the data disk is 4 GiB. Supply credentials and certificates
through the operator's existing secret provisioning path. Never bake them into
a reusable image. Keep OTLP and ClickHouse on private endpoints.

The page reports the VM job state. A provisioned VM must still receive private
DHCP, start its services, and pass an ingestion check before receiving
production traffic. This version keeps the configured telemetry routes and
ClickHouse history connection in place. Setting a lower count pauses queued
slots beyond the requested count and retains machines and disks that already
exist. Use the job retry control after resolving a placement failure.

Before cutover, test log and trace ingestion and the separate VM and load
balancer history path. Verify a restored ClickHouse backup, keep the existing
storage available, and use a stable private gateway address when adding
replicas. The built-in provisioning path does not configure that address or
perform the ClickHouse migration.

## Install the log pipeline

Install Ansible and the `ansible.posix` collection on the controller.
The storage image needs the package source for the pinned ClickHouse release.
Use cloud images with Python, the standard Ubuntu cloud-init account, and an
unformatted VMOtter data disk in slot one. Only use this recipe with a volume
owned by the monitoring service.

Add `monitoring.deployment.command` with the absolute path to the executable
`deploy.py` and set `monitoring.deployment.ssh_public_key` to a dedicated Ed25519
public key. The controller's managed SSH CA enables the worker to seed that
key and generate a per-guest host key. Set `VMOTTER_MONITORING_SSH_KEY` to the
corresponding private key file and `VMOTTER_MONITORING_VARS` to a local copy
of [vars.example.yml](vars.example.yml). Give the controller's service account
read access. Keep the password and TLS keys outside Git.

The runner connects to the DHCP address with the pinned guest SSH host key.
The gateway and database certificates must cover their generated private DNS
names. A certificate for the private regional wildcard can cover the gateway
names. Configure private DNS resolution on the controller and the monitoring
guests. The OTLP probe uses a client certificate trusted by the gateways.
The playbook sends a unique test log to each gateway and checks that each row
arrives in ClickHouse before reporting deployment success.

This playbook deploys the log and trace pipeline. Verify that the generated
private endpoints accept traffic from the controller before moving any existing
production sources. The controller keeps using its current history database and
the preexisting Collector keeps its configured output until cutover.

## Manage log storage

Deploy the matching runner, playbook and Collector template together. Set
`monitoring.deployment.manage_logs` to `true` only after the runner supports
the policy. Existing gateways retain their current configuration until an
administrator saves a log policy for the active gateways in the default DNS
region. New gateways use the template default of **on, 3 days** until a
managed policy is selected. Review the current retention before submitting
the first policy. Shortening the TTL can permanently remove older data.

In Admin → Management → Log storage & gateways, choose whether to store
incoming logs and set retention to 1–30 days. Refresh to check the last
successful deployment. Saving a policy queues a change. It does not certify
that the gateways have applied it. Turning storage off routes incoming logs
to the Collector's nop exporter. Existing rows still expire by event timestamp
during ClickHouse background merges. This is not a disk quota or an immediate
purge. Local system logs, queued batches, other ingestion paths, traces (7 days)
and VM/load balancer samples (2 days) have separate lifecycles.

Changing only the policy uses the `log_policy` tasks on existing hosts.
For a policy-only change, the runner saves each gateway's current Collector
configuration before editing it. With a managed policy, the playbook checks
that ingestion verification is enabled and the Controller can read the probe
credentials before changing any gateway. It sends mTLS probes from the
Controller and rejects responses that report rejected telemetry. It verifies the resulting
markers from the ClickHouse host before updating the log table's TTL. If the
policy play fails, the runner restores the saved Collector configuration and
reports the failure to the Controller.
Disabling the editing option or reducing the VM count does not switch off
log storage. Remove retained gateways from traffic separately. A custom
deployment command can implement the same manifest contract without Ansible.
Use the optional logs object with boolean enabled and integer days, honor
logs_only on unchanged hosts, and return success only after applying the
policy. The controller trusts that exit status.

## Observe log storage

Add an optional top-level `log_storage` connection to the Controller JSON.
Point it to the ClickHouse server receiving the OTLP logs. This can be a
different server from the instance-history endpoint.

```json
{
  "log_storage": {
    "endpoint": "https://logs.example.net:8443/",
    "netrc": "/etc/vmotter/log-storage.netrc",
    "ca_certificate": "/etc/vmotter/log-storage-ca.pem"
  }
}
```

The Controller uses fixed SELECT queries against `system.disks`,
`system.parts` and `system.part_log`. The connection user needs read
access to those tables. Keep the netrc and any private credentials outside
the repository. Local HTTP is supported on a loopback endpoint.

Admin shows the disks that hold active log parts and their shared filesystem
space. The recent write count and bytes cover new parts in a five-minute
window on the observed server. Availability depends on the part log and
recent samples. A disk total does not define a storage quota. The last
successful measurement remains visible if collection later fails.

Set `VMOTTER_VIEWER_PASSWORD_HASH` to an Argon2id hash to enable the
optional `viewer` account on the Admin or combined surface. It can read
the fleet and storage status. Its sessions have no configuration or
Console access.
