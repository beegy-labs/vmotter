# Isolated subnet on one lab worker

The Admin API exports a bridge policy from one subnet and its reserved ports.
Supply the bridge name, gateway MAC, and a mapping from port UUIDs to reserved
tap names. Use the examples below with IDs from the subnet registry.

```json
{
  "subnet_id": "3864c2c2-4955-4f98-864a-dd1996716bea",
  "bridge": "vmo_lab",
  "gateway_mac": "02:01:00:00:00:01",
  "ports": {
    "43bcf963-f119-4c1b-a093-c734655e3274": "vmp_lab01"
  }
}
```

Send the body to `POST /api/settings/internal-network/bridge-policy`. Use
the response as `vmotter_subnet_policy` for `install.yml` on an isolated
worker in the `vmotter_isolated_subnet` inventory group. The service provides
reserved IPv4 leases and local `home.arpa` names on that bridge. It leaves
the guests without an advertised default gateway. The service binds DHCP and DNS
inside a network namespace named after the bridge. A dedicated veth joins that
namespace to the bridge. The host bridge has no IPv4 address, and the namespace
has no uplink. This lets host DHCP servers retain their existing sockets.

On the prepared worker, use the policy file and reserved tap to create the VM.

```sh
vmotter create lab01 --image /var/lib/vmotter/images/ubuntu.img \
  --storage /var/lib/vmotter/vms \
  --bridge-policy /var/lib/vmotter/isolated-network/vmo_lab/policy.json \
  --bridge-port vmp_lab01
```

The worker validates the bridge and applies the policy before starting the
guest with its NIC disconnected. It verifies the active and persistent
interface configurations before enabling the live link. The persistent
interface starts disconnected after a host reboot. Run the same managed
creation command to revalidate policy and reconnect a running guest.

This example covers one host with an isolated bridge. In Admin, register the
host in the subnet's zone and bind the reserved port to the VM UUID, bridge
and tap. The Controller calls the Worker's `port-inventory` command and shows
the latest observed state under Network connections. Update enrolled Worker
binaries before using this view.

Keep port reservations assigned while their VM exists. A bound port can be
released after a confirmed connection and a recent observation that its VM
has been removed. New VM provisioning through this bridge remains in the
isolated setup described above.

## Register an existing guest network

Run the controller once to initialize PostgreSQL and register the workers. Use
the same OS account, controller configuration and database environment for
these commands. Copy [site.json](site.json) outside the checkout. Replace the
example UUID with a new UUID per physical server and keep it on subsequent
runs. Use the actual guest prefix and verified host roles. A compute entry
needs a configured worker name. Omit the worker field for infrastructure-only
machines. The current integration reads a single guest DHCP network.

```sh
vmotter register-site --config controller.json --inventory site.json
vmotter register-site --config controller.json --inventory site.json --apply
```

The first command validates the proposed registration in a transaction and
rolls it back. Review the servers, roles and prefix before applying. The
second command commits inventory only. It does not create a bridge, change
DHCP, readdress VMs or enforce network isolation. The controller rejects
VMOtter port reservations and bridge policy exports for that subnet. A
conflicting machine ID, site or subnet aborts the transaction. The displayed
lease count is an estimate from the configured lease file and pool range.
