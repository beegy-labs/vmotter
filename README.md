# VMOtter

**English** · [한국어](README.ko.md) · [Project homepage](https://vmotter.com/) · [Patch notes](https://vmotter.com/patch-notes)

**Build a small private cloud on the KVM hosts you already have.**

> **In development**
> VMOtter is a project for simple management of virtual machines and servers at homelab scale.

VMOtter provisions Ubuntu VMs on KVM and gives you a web console for
instances and a separate Admin workspace for infrastructure. Start with
one machine and add workers as you need them.

## Start small

| What you want | What to run |
| --- | --- |
| Inspect one KVM host or create a VM locally | The `vmotter` CLI and libvirt |
| Launch VMs from a browser | Add a Rust controller, local PostgreSQL and the Svelte dashboard |
| Manage more hosts | Install the same binary on each worker and add its SSH target to `workers` |

[Install on Ubuntu and launch your first VM](docs/install.md) · [Minimal controller configuration](examples/controller.minimal.json)

The Ubuntu worker installer includes Node Exporter for host metrics and reuses existing local exporters.

After configuring the controller and database, run `vmotter doctor --config <file>` to check worker connectivity and storage.

Already have a configured KVM host? From the repository root, try two read-only checks.

```sh
cargo build --locked
target/debug/vmotter capacity
target/debug/vmotter instances
```

## How it works

```text
Browser → VMOtter controller → PostgreSQL on a local Unix socket
               └── SSH → vmotter on each KVM host → libvirt → Ubuntu VMs
```

The controller picks a worker with the requested image and enough CPU and
memory. Disks stay on that host. The worker CLI runs on demand over SSH.
A controller and worker can share one machine.

**Console** is where you launch instances, inspect usage and connect to
guests. **Admin** shows the fleet, host registrations, events, tasks,
templates and network settings. Both share one dashboard by default.

Use **Manage** to change settings and **Monitor** to inspect capacity or
traffic. [Preview Admin and Console](https://vmotter.com/) with read-only
screenshots from a sample installation.

## Connect to a VM with SSH

For a VM with an applied Edge route from its public IPv4 address on TCP
22 to guest TCP 22 and a published public DNS record, use OpenSSH:

```sh
ssh ubuntu@a1b2c3d4e5f6g7h8.seoul.public.example.com
```

Use the VM's public hostname and a key authorized for its `ubuntu` account.
OpenSSH connects through the Edge with no VMOtter CLI or Console login.
If VMs share a public IPv4 address, use the VM's assigned external port:

```sh
ssh -p 2201 ubuntu@ssh.example.com
```

Console also provides browser SSH. See [guest SSH through the Edge](docs/guest-network.md#guest-ssh-through-the-edge) for routing, DNS and authentication.

## Add what you need

- [Private DHCP, DNS, shared internet and load balancing](docs/guest-network.md)
- [Isolated subnet on a single host](examples/internal-network/README.md)
- [Project access to an existing Kubernetes cluster](examples/kubernetes-project/README.md)
- [VM and load balancer history in ClickHouse](examples/clickhouse/README.md)
- [OpenTelemetry gateways and log retention](examples/monitoring/README.md)

The basic VM path runs without Ansible, Kubernetes, OpenTelemetry or
ClickHouse. Use `worker_cluster` for the cluster whose workers VMOtter manages.
Fleet can also read reports from additional clusters in `admin_clusters`.
The isolated subnet example uses the worker CLI. Web placement on managed
subnets is still under development.

## Make it yours

Follow a VM request from the [dashboard](apps/dashboard/src/App.svelte)
through the [controller](crates/vmotter-control/src/web.rs) to
[libvirt provisioning](crates/vmotter-worker/src/provision.rs).
The [CLI](crates/vmotter-cli/src/main.rs) exposes the host operations directly.

[Apache-2.0](LICENSE)
