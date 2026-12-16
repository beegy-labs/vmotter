# First release scope

VMOtter manages Ubuntu VMs from one central management node for an
operator with a few Ubuntu KVM hosts. The management node accepts
requests, tracks them in PostgreSQL, and dispatches create jobs to the
assigned worker over SSH. Workers run VMs and keep their disks locally through
QEMU, KVM, and libvirt.

Rust owns the CLI, API, instance identity, and provisioning workflow.
Svelte provides the management UI for browsers and the Tauri app.
The management node can share an existing host. The worker-local CLI
reads and creates VMs without the central node.

## Minimum for our first deployment

- Use one management node and automatically pick a registered KVM worker with sufficient capacity.
  Deliver a queued create request to that worker and record a terminal
  result without provisioning a duplicate when a request is retried.
- Provision an Ubuntu guest with local disks, inspect it, and use the
  worker-local CLI for power operations if the management node is down.
  Attach an existing guest network and obtain an address through DHCP.
- Validate the same private network on two hosts and use a stable DNS name
  for the active DHCP lease. Support an upstream DHCP NIC on demand.
- Start the Svelte dashboard with the host list, VM list, and job history.
  Add create and power controls after the API passes the worker checks.
  Package the shared dashboard in Tauri after the browser flow works.
- Keep disk snapshots, static IPs, ClickHouse, database service templates,
  and other optional services out of the initial deployment.

## Code boundaries

The CLI calls the control and worker crates. The control crate owns
PostgreSQL and will expose the central API. The worker crate owns VM
operations and builds without the control crate, so a worker can inspect
and recover VMs when the management node is unavailable. Wire formats
can live in a shared crate when both sides have a working protocol.

## VM lifecycle

- List hosts and their available CPU, memory, and local storage. Select a host automatically when the request does not pin a worker.
- Import a verified Ubuntu cloud image by path. Record its release and
  checksum with the instance. Use the generic hardware profile by default.
- Create, list, inspect, start, stop, and reboot owned instances. Scope
  write operations to instances registered with VMOtter.
- Start with 2 vCPUs, 4 GiB of RAM, a 24 GiB root disk, and a thin 100 GiB
  data disk. Support offline CPU and RAM changes with an instance on its
  existing host and disk. Deleting a VM removes its managed disks after explicit confirmation and
  keeps the provisioning record in the task history.
- Record the requested state, VM UUID, host, disk paths, and operation
  outcomes. Preserve the UUID on retry, including after a controller
  restart. Verify the resulting libvirt state before reporting success.

## Networks and addressing

- The physical management network uses the operator's existing LAN
  to reach the KVM hosts. Keep the existing LAN configuration during development.
  The router will own LAN DHCP when that handover is made, and the switch
  will forward traffic.
- The guest private network uses a Linux bridge with a VXLAN overlay
  between hosts. Start with one VNI and a guest subnet that does not
  overlap existing routes. A DHCP service reachable in the guest network
  leases addresses. VXLAN carries the Layer 2 traffic between the hosts.
- Use a separate uplink for external access. An internal-only VM can use
  the guest gateway for outbound access when needed. VMs that must join an
  upstream LAN can opt in to a second NIC attached to an approved bridge.
  That NIC takes a lease from the upstream DHCP server. The private route has
  higher priority by default when both NICs are present. The router owns public ingress
  and firewall policy.
- On the management node, associate the VM UUID with its VXLAN NIC MAC
  address. Resolve the active lease on that guest network from DHCP
  and publish `<private-id>.private.example.com` in internal DNS. Reserve
  `<public-id>.public.example.com` with an independently generated label.
  Keep the name stable and replace its A record on a lease change.
  Remove stale records when a lease expires or an instance is deleted.
  Use the internal NIC identity for this record when a VM has two NICs.
- The management node manages records. Clients connect to the guest
  through the private network or the VXLAN gateway, with routes and
  firewall rules for management LAN and VPN clients. Verify that an
  existing DNS record and data path remain usable during a management
  node outage while the lease and resolver remain available.
- Give applications a stable service alias when a VM might be replaced.
  The UUID hostname follows an instance across reboots and lease changes.
  Replacing the instance creates a new UUID and can reuse the service alias.

## Edge Agent

Run `vmotter edge` on the ingress host. The controller stores desired HTTP and
TCP routes by VM UUID. It resolves active DHCP leases before issuing an edge
snapshot. The agent receives that snapshot using a scoped credential, validates
destinations, and updates its own Nginx instance and nftables table. It reports
the applied revision to the controller. Jobs with no active private lease
are omitted from forwarding rules.

TCP rules require an allowed public ingress endpoint. An applied route from
public TCP 22 to guest TCP 22 can publish the VM's exact DNS-only A record
through the configured Cloudflare integration. Guests that share one
public IPv4 use separate forwarded ports. See [guest SSH through the
Edge](guest-network.md#guest-ssh-through-the-edge).

## Persistence and service deployment

- PostgreSQL stores the desired VM configuration, request identity, and
  operation history. Use libvirt to read current VM state. Keep the
  host-local recovery path available if PostgreSQL is down.
- Treat ClickHouse as an optional history backend for utilization and
  metrics. A ClickHouse outage can remove historical charts while the
  API continues to manage VMs.
- Add service deployment after the VM lifecycle works on both hosts.
  Introduce PostgreSQL and Redis as opt-in service definitions using the
  same VM provisioning path. Each definition can declare an image,
  resource defaults, data volume, and health check. Add initialization
  and restore procedures for each service as it becomes available.
  VMOtter's own PostgreSQL must have a documented recovery path outside
  the central job queue.

## Web dashboard and app

- Use one Svelte frontend for the browser dashboard and the installed
  Tauri app. Build the UI as static assets so the browser can receive
  those assets directly from the Rust service and Tauri can bundle them.
- Use the same Rust API and provisioning logic for the browser and the
  Tauri app. CLI commands share the same validation and state model.
  The installed app is a management client and requests changes over
  the authenticated API.
- Separate the instances, launch, tasks and access rules views. Show host
  capacity in the launch view. Add
  create, start, stop, and reboot through the same VM operations as the
  CLI. Show the current internal address and its DNS name when known.
- Run the API and serve the static dashboard in one process. Operators
  can use the CLI locally with the HTTP service stopped. Measure idle
  CPU and memory with the web service running on the N100.
- Serve the dashboard and API through authenticated HTTPS on the
  management network or VPN. Reject unauthorized VM operations and
  record which operator initiated each change.

## Status and gaps

| Area | Available | Remaining |
| --- | --- | --- |
| VM lifecycle | Worker-local inventory, creation, and power commands. Local root and data disks. | Image catalogue and checksum recording, capacity checks, offline CPU and RAM changes, and data recovery drills. |
| Management node | Authenticated API, configured workers, PostgreSQL job queue, SSH dispatch, and worker results. Manual retry resumes interrupted create jobs. | Automatic worker registration, host capacity, production configuration, and restart recovery drills. |
| Network and DNS | Attach one guest NIC. Publish UUID DNS from the dnsmasq IPv4 lease file. Verified a VM address and DNS lookup across a two-host test VXLAN. | Persistent VXLAN and LAN/VPN routes, live lease-file integration on the target deployment, and a separate external NIC. |
| Clients | Rust CLI and authenticated Svelte admin for creation, retry, job history, and private DNS. | Live instance inventory and power controls in the browser, and the Tauri app. |
| Operations | Manual KVM and PostgreSQL verification. | Release automation, measurements of idle resource use, and a restore runbook. |

## Release checks

1. Run the Rust CLI on a real KVM host. Boot an Ubuntu guest from a verified
   image and repeat the create request without provisioning a second VM.
2. Connect one guest to the internal network, then verify DHCP and traffic
   between guests on two hosts over VXLAN. Check the effective MTU and
   confirm guest DHCP broadcasts stay off the physical LAN.
3. Attach an external NIC in a test network and verify its DHCP lease and
   the guest's default route. Verify that a change in the internal lease
   updates DNS, that the old record disappears, and that LAN and VPN
   clients can reach the service through the intended private route.
4. Stop and start a VM with an attached data disk and verify its contents,
   then repeat after an offline CPU and RAM change.
5. Verify the browser dashboard and Tauri app show the same VM and
   job state. Start or stop a VM from each client and verify the
   resulting state through libvirt.

## Later releases

Defer static guest leases, a public IP pool, software-defined routing
beyond the first guest gateway, an in-browser guest console, self-service projects,
provider-managed load balancing, shared storage, live migration, and
automatic failover. Keep backups and restore runbooks for production data
even while snapshot automation and a backup UI are deferred. CKS and
Kubernetes lifecycle management are outside this release.

## References

- [Linux VXLAN documentation](https://docs.kernel.org/networking/vxlan.html)
- [libvirt network configuration](https://www.libvirt.org/formatnetwork.html)
- [Kea DHCP and DNS updates](https://kea.readthedocs.io/en/latest/arm/dhcp4-srv.html)
- [Tauri static frontend configuration](https://v2.tauri.app/start/frontend/sveltekit/)
