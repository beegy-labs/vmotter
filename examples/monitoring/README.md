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
