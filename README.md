# VMOtter

**English** · [한국어](README.ko.md)

VMOtter is an open-source tool for running Ubuntu VMs on a few KVM
hosts. Create VMs from the web dashboard and run them on existing Ubuntu
workers with libvirt. The management node uses PostgreSQL for job history.

## Try it

Install `virtinst`, `qemu-utils`, and `libvirt-clients` on the worker.
Use an account with access to libvirt and the VM storage directory.
On the management node, build the CLI and dashboard:

```sh
cargo build --locked
npm --prefix apps/dashboard ci
npm --prefix apps/dashboard run build
```

Install the `vmotter` binary on the workers and verify their SSH host
keys. Copy [the example config](examples/controller.json) outside the
repository and set the worker addresses, storage paths, and verified
Ubuntu images. Keep the original qcow2 images in place because the
VMs use them as backing files.

Set `VMOTTER_DATABASE_URL` to a PostgreSQL Unix socket connection and
`VMOTTER_ADMIN_TOKEN` to a random token of at least 32 characters. Sign in as `admin` with the
token, or set `VMOTTER_ADMIN_PASSWORD_HASH` to use a separate Argon2id
password hash. Set a separate password before exposing the dashboard
through an HTTPS proxy.

Change the administrator password under **Settings → Account**. The change
revokes active sessions. Password hashes and sessions are stored in
PostgreSQL, so users stay signed in after controller restarts. The dashboard uses the browser language by default and remembers its language
selector between visits.

```sh
target/debug/vmotter serve --config /path/to/controller.json
```

Open `http://127.0.0.1:8088` on the management node or via an SSH
tunnel. Choose a VM template to launch an instance. VMOtter selects the worker.
In **VM templates**, edit the images and sizes available for future launches.

For separate HTTPS dashboards, set `dashboard_hosts.console` and
`dashboard_hosts.admin` in the controller config. Send each hostname to
the controller with its own verified Host header. The instance console
handles instances, SSH keys, and load balancers. The infrastructure dashboard handles
task history, VM templates, node capacity, networking, and account settings.

In the instance console, open **SSH keys** or the SSH section of the VM
launch form. Paste an Ed25519 or RSA public key, or select a PEM or public
key file. The browser extracts the public key locally. VMOtter adds the key to `ubuntu` on new VMs and syncs reachable managed
VMs. Removing a key revokes it when each managed guest next syncs. Keep
the private key on the device. With network access to the VM and the
device's default SSH key, use `ssh ubuntu@VM_HOSTNAME`.

Select **Open browser SSH** to open a terminal in the console.
The VMOtter CLI also supports access over the console HTTPS endpoint:

```sh
vmotter ssh --console https://console.example.com VM_NAME_OR_UUID
```

Use the console's `admin` password at the prompt. VMOtter issues a temporary
SSH certificate and connects to the VM's private DHCP address over HTTPS.
Set `ssh_user_ca` to the path of an Ed25519 CA created for guest SSH, configure
private DHCP, and enable WebSocket upgrades in the console proxy. Existing
VMs must have the guest SSH configuration before they can connect.

Set a new worker's initial vCPU allocation with `cpu_allocation_percent` in
its registration config, or change it under **Nodes** after registration.
The default is 100%. VMOtter reserves one logical CPU on workers with more
than two, then applies the percentage to the remaining CPU count. The vCPU
budget includes stopped VMs. Changes under **Nodes** persist in PostgreSQL
and override the registration value.

[Guest networking and DNS](docs/guest-network.md) ·
[Release scope](docs/scope.md)

## License

[Apache-2.0](LICENSE)
