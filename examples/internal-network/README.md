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

For Console placement, install the bridge with an empty port list on a Worker
registered in the subnet's Zone. Upgrade that Worker and the Controller, then
add the subnet UUID to the Controller configuration. Reserve the real physical,
management, and Kubernetes Pod and Service prefixes used at the installation.

```json
{
  "reserved_networks": ["192.168.1.0/24", "10.244.0.0/16", "10.96.0.0/12"],
  "managed_subnets": {
    "3864c2c2-4955-4f98-864a-dd1996716bea": {
      "worker": "node-1",
      "bridge": "vmo_lab",
      "gateway_mac": "02:01:00:00:00:01"
    }
  }
}
```

The Console reserves a port and creates the job together. The Worker applies
the bridge filter and DHCP reservation before it connects the NIC. Creation
completes after the reserved MAC and lease are confirmed. Managed VMs use
subnet-local DNS and have neither internet access nor public forwarding in
this setup. The Controller reconciles the bridge policy every 30 seconds.
Deleting a managed job removes its rules and DHCP reservation. Its address
stays reserved for an hour to cover the previous DHCP lease.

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

## Give a project account Console access

Configure separate Admin and Console hostnames. An infrastructure administrator
can create or rotate a project's Console account with
`PUT /api/settings/project-accounts/{project}` on the Admin hostname. The
request body contains `username` and `password`. Project and username use
lowercase letters, numbers, and hyphens. The administrator keeps the
`default` project.

The project account signs in on the Console hostname and can create and
delete its VMs, and read their inventory and metrics. In Admin, select the
project when registering a VPC. Configure the VPC's managed subnet on a
Worker before offering it in Console. The project account must choose a
subnet in its own project to launch a VM. The project account cannot launch
onto the shared guest network. Rotating its credentials revokes its sessions. `DELETE /api/settings/project-accounts/{project}`
revokes access while retaining the project and its resources.

Project accounts can also create HTTP load balancers for ordinary VMs on
Edge-managed overlay subnets within one VPC. Configure a private or public
load balancer domain, and run compatible Controller, Edge, and Worker versions.
VMOtter assigns the hostname and enables each backend after confirming its
DHCP lease and Worker NIC. Console offers separate VKS service entry points.
The default project can also use its managed VPCs or the shared guest network.
Choose one network per load balancer. For managed private endpoints, set the
Edge private listener to an address the VPC can reach. The listener checks
the client's source address against the VPC's subnets.

New managed VMs launched with the Controller SSH CA can use project device
keys from Console. Register the public key, choose the VM and download its
five-minute SSH certificate and host key. Connect with the matching local
private key from a network allowed by the VM security group. Removing the key
stops certificate renewal. Existing certificates expire on schedule, and
established SSH sessions follow the VM's SSH configuration.

To connect through a shared public IPv4 address, configure the regional
wildcard DNS record and a certificate whose DNS names cover
`*.<region>.public.<zone>`. Enable the Edge SSH TLS listener and set the same
port in the Controller configuration. Then enable public SSH from the VM's
Console details. Use the OpenSSH configuration shown with the issued
certificate. The public endpoint forwards the SSH stream to the VM's port 22
after Edge DHCP and Worker NIC verification. It uses the same shared port for
all enabled VM hostnames.
