# Install VMOtter on Ubuntu

[English](install.md) · [한국어](install.ko.md)

This walkthrough uses a fresh Ubuntu 24.04 amd64 KVM worker and an Ubuntu controller. They can be the same machine. Run commands as a regular user with sudo access. Build from the repository root. The examples assume an existing SSH account on the worker and a fresh database on the controller.

## 1. Build once per target platform

Install [stable Rust with Cargo](https://rustup.rs/) and a C toolchain. The web dashboard also needs [Node.js](https://nodejs.org/en/download) with npm. Use Node 22.12+ in the 22.x line or a newer supported LTS. Skip the npm commands for a CLI-only host.

```sh
sudo apt update
sudo apt install build-essential pkg-config
cargo build --locked
target/debug/vmotter --help

npm --prefix apps/dashboard ci
npm --prefix apps/dashboard run build
```

The outputs are `target/debug/vmotter` and `apps/dashboard/dist/`. For an optimized binary, use `cargo build --release --locked` and substitute `target/release` below. Copy the installer and compatible Linux binary to each worker. On a single machine, run `sudo bash scripts/install-worker.sh target/debug/vmotter` directly and skip the remote commands in step 2.

## 2. Prepare each KVM worker

Run these commands from the build host using the worker's SSH account. Access to system libvirt grants extensive control over the host. Use a trusted account. See [Ubuntu's libvirt guide](https://ubuntu.com/server/docs/how-to/virtualisation/libvirt/).

```sh
scp target/debug/vmotter scripts/install-worker.sh vmotter@worker-01:~/
ssh -t vmotter@worker-01 'sudo bash ~/install-worker.sh ~/vmotter'
```

The installer enables Ubuntu’s `prometheus-node-exporter` on loopback by default. It reuses a healthy local exporter on port 9100. Check with `curl -fsS http://127.0.0.1:9100/metrics` on the worker. For private collection, pass `VMOTTER_METRICS_CONTROLLER=192.168.1.10` after `sudo` with the actual controller IPv4 address. The installer binds to the private route source and applies a systemd IP allowlist. Keep port 9100 off public networks. Use `VMOTTER_NODE_EXPORTER=0` after `sudo` to skip management. Existing custom installations remain under operator control. Installing the exporter alone does not enable dashboard history.

Start a new SSH session on the worker to pick up the group. Verify hardware virtualization and system libvirt. The example uses the active network named `default`. If it exists but is inactive, start it with `virsh -c qemu:///system net-start default`. If you already have another active network, use its name everywhere below.

```sh
ls -l /dev/kvm
virsh -c qemu:///system list --all
virsh -c qemu:///system net-list --all
vmotter capacity
vmotter instances
```

## 3. Prepare a base image on the worker

Use a verified qcow2 image. This example downloads the [Ubuntu 24.04 cloud image](https://cloud-images.ubuntu.com/noble/current/) and checks its SHA-256 digest against the published list. For independent authenticity checks, verify the signed list with a trusted Ubuntu signing key. Run the block once on a fresh worker. **Never replace a backing image in use.** Give upgrades a new path and image alias.

```sh
(
  set -eu
  base=/var/lib/libvirt/images/vmotter
  image=noble-server-cloudimg-amd64.img
  url=https://cloud-images.ubuntu.com/noble/current
  workdir=$(mktemp -d)
  cd "$workdir"
  curl -fLO "$url/$image"
  curl -fLO "$url/SHA256SUMS"
  sha256sum --check --ignore-missing SHA256SUMS
  qemu-img info "$image"
  sudo install -d -m 0755 "$base"
  sudo install -d -o "$(id -un)" -g "$(id -gn)" -m 0711 "$base/guests"
  sudo test ! -e "$base/$image"
  sudo install -m 0644 "$image" "$base/$image"
  unlink "$image"
  unlink SHA256SUMS
  cd /
  rmdir "$workdir"
)
```

The SSH account needs write access to the guest directory. QEMU must be able to traverse it and read the backing image. The default VM has a 24 GiB root disk and a 100 GiB data disk. These are virtual sizes. Budget for growth on each host.

### Optional local VM

For CLI-only use, stop here after running the following commands. This creates a real VM outside the controller's job history. Skip it if you want your first VM to be managed from the dashboard.

```sh
vmotter create local-demo --network default \
  --image /var/lib/libvirt/images/vmotter/noble-server-cloudimg-amd64.img \
  --storage /var/lib/libvirt/images/vmotter/guests
vmotter instances
```

**Guest access:** The minimal setup verifies boot and inventory. An unmodified cloud image has no login credential supplied by these commands. For browser or managed SSH, complete step 7 before creating the guest.

## 4. Connect the controller to its workers

On the controller, install the tools below. Replace `vmotter@worker-01` with the real SSH target, even for a controller on the same host. For example, use `your-user@localhost`. Configure key-based login for the account running the controller. Compare the host fingerprint with the worker's console before accepting it on the first connection.

```sh
sudo apt update
sudo apt install postgresql openssh-client openssl
ssh vmotter@worker-01 /usr/local/bin/vmotter --version
ssh -o BatchMode=yes -o StrictHostKeyChecking=yes vmotter@worker-01 /usr/local/bin/vmotter capacity
mkdir -p "$HOME/.config/vmotter"
cp -n examples/controller.minimal.json "$HOME/.config/vmotter/controller.json"
```

Edit the copy of [controller.minimal.json](../examples/controller.minimal.json). Set `ssh_target`, `network` and absolute paths **on the worker** for `binary`, `storage` and each image. Keep the worker key stable. The controller registers configured worker names at startup. To add a worker, repeat steps 2–3, check SSH, add another entry under `workers` and restart the controller. Use the same image alias for equivalent images across hosts.

## 5. Create the controller database

Run the first two commands once for a new role and database. This example uses [Ubuntu's default local peer authentication](https://ubuntu.com/server/docs/how-to/databases/install-postgresql/). Use the same non-root OS account for setup and startup. VMOtter only accepts PostgreSQL Unix sockets. Change the socket directory if needed.

```sh
sudo -u postgres createuser "$(id -un)"
sudo -u postgres createdb --owner="$(id -un)" vmotter
export VMOTTER_DATABASE_URL="host=/var/run/postgresql dbname=vmotter user=$(id -un)"
```

The server creates and upgrades its tables on startup. No separate initialization command is required.

Optionally check the configuration, dashboard entry file, PostgreSQL connection, worker capacity over SSH and free space on each storage filesystem. A failed worker check names the worker and returns a nonzero exit status. This check does not initialize the database or create VMs. Verify image boot, DHCP and external access separately.

```sh
target/debug/vmotter doctor --config "$HOME/.config/vmotter/controller.json"
```

## 6. Start the dashboard

Generate a token once, store it in a password manager and load it into the controller's environment on every start. The token remains an API credential after changing the web password. Keep it out of Git and logs. The following Bash example reads the saved value without echoing it. Use the same shell as step 5.

```bash
openssl rand -hex 32
read -rsp 'VMOTTER_ADMIN_TOKEN: ' VMOTTER_ADMIN_TOKEN
echo
export VMOTTER_ADMIN_TOKEN
target/debug/vmotter serve --config "$HOME/.config/vmotter/controller.json"
```

Open [127.0.0.1:8088](http://127.0.0.1:8088). From another machine, run `ssh -N -L 8088:127.0.0.1:8088 user@controller` and open the same URL locally. The server only binds to loopback. If starting outside the repository, pass `--dashboard /absolute/path/to/apps/dashboard/dist`.

1. Sign in as `admin` with the token. Set a separate password in **Settings → Account**. The change revokes active sessions. For initial setup you can also supply an Argon2id hash via `VMOTTER_ADMIN_PASSWORD_HASH`. A saved database password takes precedence.
2. Check **KVM hosts** for registration and **Nodes** for the latest capacity sample. A registered name alone does not prove SSH connectivity.
   Open the host details to see when this Controller loaded its configuration. Administrators can also see the file path.
3. In **Instances**, choose **Launch instance**, select **Small** and enter `demo-01`. Follow the job under **Tasks** and run `vmotter instances` on the selected worker. To connect to the guest, configure step 7 before launch.

## 7. Optional guest access and networking

The controller's SSH connection to the worker is separate from SSH into a VM. For managed guest access, use [the private network guide](guest-network.md) and [the DNS example](../examples/controller.json). Configure an active worker network and matching private DHCP. The controller needs a readable dnsmasq lease file, a writable DNS output directory and network access to the guest addresses. Registering a subnet in Admin does not start DHCP.

- **Worker** — Install `cloud-image-utils` and `openssh-client` for `cloud-localds` and `ssh-keygen`. Use a cloud-init image.
- **Controller** — Generate a dedicated Ed25519 CA with `ssh-keygen -t ed25519 -N '' -f "$HOME/.config/vmotter/guest_ca"`. Restrict the private file to the controller account. Set the top-level `ssh_user_ca` to its absolute private key path alongside `dns`. Restart and launch a new VM. Existing guests need separate SSH configuration.
- **Console** — Register a device key under **SSH access** and apply key authentication to the VM's `ubuntu` user. Console also supports browser SSH and one-time passwords for a separate guest account.
- **Edge** — To connect using OpenSSH, follow [guest SSH through the Edge](guest-network.md#guest-ssh-through-the-edge). Use the assigned hostname for a dedicated TCP 22 route.
- **HTTPS** — Set separate `dashboard_hosts.console` and `dashboard_hosts.admin` hostnames if needed. Route only those verified hosts through the proxy, preserve the Host header and allow WebSocket upgrades for browser SSH.

### Shared SSH by hostname

Move management SSH to a separate address or port and verify a second login. Route public TCP 22 to a dedicated local Edge address and point regional public DNS at that ingress. Remove conflicting port 22 forwards and SSH TLS listener settings.

1. Set `"ssh_version_listen": "192.0.2.10:22"` on Edge using the actual local address. Run `systemctl enable --now vmotter-edge-ssh.service vmotter-edge.timer`.
2. Set `"ssh_version_addendum": true` on the controller and restart it. New public shared-network guests in the default project register automatically with a public hostname and active lease. Enable public SSH in Console for existing guests.
3. After Edge confirms the route, use the Console command with OpenSSH 10.0 or later. The hostname travels in cleartext. Verify the guest host key on first use.

```sh
ssh -o VersionAddendum=%h ubuntu@abc.seoul.public.example.com
```

Withdrawal or lease expiry closes the connection. A restarted listener waits for fresh policy. To roll back, stop the listener and restore both configurations and the management access path.

## 8. Managed VKS nodes

Open **VKS → Clusters**, select a cluster, then open **Nodes**. An operator
can add nodes to a ready cluster by choosing a subnet, a compatible image
and size, and a count. VMOtter manages placement and replacement internally.
A pending node appears before it is ready. If the latest observation for the
current cluster generation is missing or older than 90 seconds, the console
shows that readiness is unknown.

The CLI uses the Console HTTPS origin and prompts for your account password.
Set `CONSOLE`, `USERNAME` and `CLUSTER` to the origin, login and cluster UUID.

```sh
vmotter vks --console "$CONSOLE" --username "$USERNAME" list
vmotter vks --console "$CONSOLE" --username "$USERNAME" nodes "$CLUSTER"
vmotter vks --console "$CONSOLE" --username "$USERNAME" node-options "$CLUSTER"
```

- For `add-nodes`, use the subnet, release, template and template revision from
  `node-options`. Keep the same request UUID and parameters when retrying a lost response.
- Review every affected node in `nodes` before using `update-nodes`. Supply the listed
  node IDs together and the matching revision. Refresh the list if membership changes.
- `remove-node` takes one node UUID. Removing a provisioned node drains it and
  removes its local disks. Confirm that workloads and data can move first.
  The address stays reserved until cleanup and network withdrawal are confirmed.

### Shared Kubernetes reporting

VMs work without a cluster. The optional `worker_cluster` and
`admin_clusters` settings provide separate reports for existing installations.
Each additional entry needs a unique DNS label other than `default`, absolute
`kubectl` and `kubeconfig` paths, a `node_pool` and a `join.admission_command`.
The controller calls the command with `overview` and reads JSON.
See [cluster configuration](../crates/vmotter-control/src/vks/worker_cluster.rs),
[report validation](../crates/vmotter-control/src/web/admin_fleet.rs)
and [shared cluster access](../examples/kubernetes-project/README.md).

The optional `worker_template_release` selects an image in `worker_releases`
for the initial template. Existing templates and deployed nodes keep their release.

## Troubleshooting and upgrades

| Symptom | Check |
| --- | --- |
| Dashboard fails to start | Verify `dist/index.html`, the socket and DB role, the token (at least 32 printable non-space ASCII characters) and all absolute paths. |
| No eligible worker | Repeat the batch SSH check as the controller user. Verify the template image alias, active network and free CPU and memory. Stopped VMs still count toward the vCPU budget. |
| VM runs but SSH is unavailable | Check the guest's cloud-init configuration, active lease, SSH credentials and route. For public SSH, check the Edge status and the VM’s exact DNS record. |
| Expected different CPU limits | The value saved under **Nodes** overrides the worker's `cpu_allocation_percent` setting. Its default is 100%. |

Before upgrading, back up PostgreSQL, the configuration, keys and VM storage including backing images. Rebuild both artifacts, update the workers and restart the controller with the same database and credentials. Recheck capacity and existing instances before launching more.

### Installation overview

The Admin monitor lists Master, Edge, and Node roles from the physical inventory. Registration, verified installation, and recent responses have separate counts. A machine running multiple roles contributes once to the physical server count.

To persist role observations, preview the existing site registration with an output destination, then use `--apply` to write it.

```sh
vmotter register-site --config controller.json --inventory site.json --role-bindings installation-roles.json
vmotter register-site --config controller.json --inventory site.json --role-bindings installation-roles.json --apply
```

Set `VMOTTER_ROLE_BINDINGS_FILE` to the resulting file on the Master and restart the service to load it. For an installation with one authenticated Edge, pass `--dedicated-edge <physical-server-uuid>` when generating the file. Use this option when the existing Edge token is dedicated to that server. On reinstall, include `--rotate-binding <physical-server-uuid>` with `--apply` to clear that machine's old role observations. A regular service restart preserves the installation generation.
