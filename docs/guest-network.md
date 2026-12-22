# Guest networks and private DNS

VMOtter connects each VM to an active libvirt network selected in
the worker configuration.

## Shared internet on one host

On Ubuntu with KVM, libvirt, and a local VMOtter service account, use
the [shared internet playbook](../examples/shared-internet/install.yml).
Add the host to the Ansible inventory under `vmotter_gateway`. Install the
`ansible.utils` collection and `netaddr` in the environment running Ansible.

```sh
ansible-playbook -i inventory.yml examples/shared-internet/install.yml
```

Set the worker's `network` to `vmotter-home` and add the following
controller configuration when the controller runs on the same host.

```json
{
  "dns": {
    "suffix": "home.arpa",
    "leases": "/var/lib/vmotter/shared-internet/leases",
    "hosts": "/var/lib/vmotter/shared-internet/hosts/instances.hosts"
  },
  "guest_network": {
    "management": "shared",
    "gateway_host": "gateway-01",
    "gateway": "172.29.40.1",
    "prefix": 24,
    "dhcp_range": ["172.29.40.40", "172.29.40.240"]
  }
}
```

For an existing guest network, use **Admin → Domains → Guest network →
Register existing network**. Enter the gateway, subnet prefix, and the
DHCP range if known. The controller stores this registration in PostgreSQL.
It takes precedence over an external profile in the configuration file.
An Ansible-managed shared profile stays read-only in Admin.

Configure `dns.leases` on the controller when it can read the existing
dnsmasq lease file. The remaining address count uses unexpired leases
inside the registered pool. Registration updates what Admin displays.
Configure DHCP, DNS, routing, and the workers separately.

The installer starts with `172.29.40.0/24` and chooses another private /24
from its candidate list if a route overlaps. It gives the gateway the first
usable address and leases `.40` through `.240`. Set `vmotter_guest_cidr`
to choose a particular free RFC 1918 /24. Include Pod and Service CIDRs under
`vmotter_guest_reserved_cidrs` if they are absent from the host routing
tables. The selected network is written to
`/etc/vmotter/shared-internet/subnet` so subsequent runs preserve leases
and reject accidental subnet changes. Set `vmotter_guest_suffix` to match the DNS settings in the
controller. The playbook binds DHCP and DNS to the guest bridge and uses the
host's IPv4 default uplink for NAT. A change of uplink interface requires
restarting `vmotter-home-gateway`. Existing host firewall rules can still
block traffic and must allow the guest DHCP, DNS, and forward paths.
LAN and WAN clients cannot initiate routed connections into the guests
through this gateway. VMs on the same bridge share its layer-2 network.

From a new guest, check `ip -4 route`, resolve an external hostname, and
run `curl -4 --fail https://example.com`. For Kubernetes, repeat DNS and
HTTPS checks from a scheduled Pod. The worker VM uses the guest network
and the configured CNI must route or masquerade Pod traffic through the
worker's guest IP. For Cilium with BPF masquerading, check that the
DHCP uplink appears under **Masquerading** in `cilium-dbg status`.
The Kubernetes project example has an egress policy that permits
cluster DNS and project-local traffic. Add the
[internet policy](../examples/kubernetes-project/internet-egress.json)
to that project's manifests to allow outbound public IPv4 traffic.
Keep the existing DNS rule and include any additional non-public
networks in the policy's exclusions when adapting it to another cluster.
With the [project internet operator](../examples/kubernetes-project/internet-operator.yaml)
configured, **Console → Connectivity → Pod internet** switches the
project-wide policy between shared and internal modes. The controller
uses a dedicated kubeconfig through `project_internet.kubeconfig` and
an absolute executable path through `project_internet.kubectl`.
The selected mode covers the project namespace, including its Pods on
differently placed workers.

For managed VKS VPCs, add the approved VPC UUIDs to
`project_internet.vpcs`, then download and install each updated VPC policy
bundle from Admin. The bundle grants the same dedicated operator access
to the named policy in each selected namespace and initializes that
namespace to **Internal only**. Apply the bundle when provisioning or
resetting the policy. In **Console → VKS → kubectl**, select a VPC to
change only its namespace's mode. VKS workload guard rules remain in
effect. Public IPv4 connectivity also needs an internet-enabled Edge
subnet and Cilium masquerading through the worker data address. To
withdraw the opt-in, switch the namespace to **Internal only** before
removing its VPC UUID from the controller configuration.

For a VM with managed SSH, open its Console details and select
**Check internet from VM**. VMOtter connects using the VM's active DHCP
lease and its pinned SSH host key, then checks IPv4 DNS and HTTPS from
inside the VM. The default probe is `example.com`. Set
`internet_probe_host` in the controller configuration to use another
HTTPS hostname with a valid certificate. If the guest cannot be reached
over managed SSH, the check remains unverified.

### Internal-only VMs

After applying the shared internet playbook, set
`internal_only_gateway` in each eligible controller worker configuration
to the private IPv4 address of its DHCP server. For the example network it
is `172.29.40.1`. The Console offers **Internal only** at launch when at
least one configured worker supports it.

Libvirt applies the filter at the virtual interface before the VM boots.
It learns the guest address through DHCP, keeps IPv4 traffic inside the
guest subnet, and drops IPv6. Private DNS and shared-subnet communication
remain available. VMOtter omits the public hostname and prevents edge rules
and public load balancers from publishing an internal-only VM. This mode
uses a shared subnet. An application listening on another VM can still
choose to forward traffic outside that subnet.

For launches using the CLI directly, pass
`--internal-only-gateway 172.29.40.1` with the private network.

## VXLAN

To expand a shared internet installation, keep exactly one
`vmotter_gateway` and add KVM hosts to `vmotter_workers`. Assign a
unique `vmotter_vxlan_address` to each participant, including the
gateway, using its LAN IPv4 address. Router DHCP reservations keep
these underlay addresses stable. Allow UDP 4798 between those LAN
addresses. The VXLAN port is for a trusted LAN.

```sh
ansible-playbook -i inventory.yml examples/shared-internet/expand.yml
```

Use the same `vmotter-home` libvirt network for all workers. They share one
DHCP service, DNS resolver, and NAT gateway. The guest MTU is 1450,
which requires an underlay MTU of at least 1500. Rerun the playbook
on every participant after changing a peer address. Existing guests may
need to renew DHCP after an MTU change.

For an operator-managed multihost network, use a guest subnet separate from
the physical LAN. Create a dedicated
bridge on each worker, then attach a VXLAN port with the same VNI and
UDP destination port on each side. A two-host lab can use unicast peers.
Choose an MTU that accounts for VXLAN encapsulation and validate it
before moving workloads. Expose each bridge to libvirt by registering
a network with bridge forwarding. Use the same network name on each
worker.

Give one guest gateway an address on the VXLAN subnet. Attach the DHCP
service to that guest network and use one authoritative lease pool per
subnet. Configure routing or NAT at the gateway when access outside the
guest network is required. Make the intended management LAN and VPN
routes explicit.

## Private DNS

Configure the control process to read a guest dnsmasq IPv4 lease file and
publish a hosts file in a separate directory. Serve that directory with
an internal DNS resolver using dnsmasq `hostsdir`. Set the suffix to the
operator's private domain. VMOtter replaces the hosts file as leases
change or expire. VPN and LAN clients need both access to the private
resolver and a route to the guest subnet.

VMOtter reserves `<private-id>.<region>.private.<suffix>` for each instance and
publishes the address when the VM receives a DHCP lease. The label is
a stored, random 16-character value. It is generated independently of
the public label, display name, and internal IDs. Set the default region
under **Infrastructure → Domains**. The controller assigns it to new VMs
and instances that have no region yet. Changing the default later keeps
the region of previously assigned instances.

## Public VM hostnames

Set `cloudflare_zone` on the controller to reserve
`<public-id>.<region>.public.<zone>` alongside each private name. VMOtter generates
a separate random 16-character value for the public label. A reserved
name indicates the intended address. Public connectivity requires ingress
for the protocol in use.

Under **Infrastructure → Domains → Cloudflare DNS**, save a token with
Zone Read and DNS Write and select an active zone. In the same screen,
assign a public IPv4 or IPv6 address to each region. The controller publishes
a DNS-only wildcard such as `*.seoul.public.example.com` pointing to that
region's address. The regional gateway serves any HTTPS certificates for
a DNS-only route.

A regional wildcard maps multiple hostnames to the same address. For
individual SSH endpoints, the controller publishes an exact DNS-only A
record when an applied edge rule forwards public TCP 22 to guest port 22
and the guest has an active private DHCP lease. Exact records take
precedence over the regional wildcard. The controller updates and removes
its own records. Configure external IPs and firewall routes on the edge.

For Cloudflare HTTPS ingress, serve the public namespace through the guest
tunnel and verify a TLS certificate covering `*.public.<zone>` at the
edge. Full-setup Cloudflare Universal SSL covers the apex and single-label
subdomains. Enable `public_vm_https` on the controller after verifying TLS,
then allow Cloudflare web publishing under **Infrastructure → Domains**.
Select **Publish a web service on HTTPS** and the guest HTTP port at launch.
The forwarding target follows the active private DHCP address and is removed
with the instance. Previously published web routes keep their working
hostnames. Private names generated by earlier releases are replaced.

## Guest SSH through the Edge

Run the VMOtter Edge Agent on the ingress host and allow it to reach the
guest's private IPv4 address on TCP 22. Add a route in **Admin → Access rules**
from an allowed public IPv4 endpoint to the VM's TCP 22. The route becomes
usable when the Edge applies it and the VM has an active private DHCP lease.
The external router and firewall must deliver that TCP endpoint to the Edge.
Internal-only VMs are excluded from public forwarding.

For port 22 on an IPv4 address assigned to a single VM, connect to the VM's
public name after its exact DNS-only A record is published:

```sh
ssh ubuntu@a1b2c3d4e5f6g7h8.seoul.public.example.com
```

OpenSSH authenticates to the guest. Use the key authorized for `ubuntu`
or the separate username shown when Console issues a one-time password.
Each public IPv4 and TCP port can forward to one VM. When VMs share a
public IPv4, give each VM a separate forwarded port. For example, if the
Edge forwards TCP 2201 from `ssh.example.com` to the VM, run:

```sh
ssh -p 2201 ubuntu@ssh.example.com
```

The regional wildcard can also resolve to the shared ingress address.
The applied TCP rule selects the VM.

## Load balance a web service

In the instance console, create a load balancer under **Networking → Load
balancers** and select VMs with their HTTP ports. When private ingress is
configured, the controller publishes `lb-<name>.private.<suffix>` on the
overlay resolver. Enable **Public HTTPS** to serve the same targets through
the Cloudflare tunnel at `lb-<name>.<zone>`.

The Edge Agent generates one Nginx upstream for both listeners and distributes requests
round-robin. Connection errors, timeouts, and gateway errors temporarily
exclude a target. Each backend uses its current private DHCP address.

Set `dns.load_balancer_address` to the HTTP ingress address on the
overlay. Configure the Edge Agent's `private_listener` on a separate
loopback or VXLAN port. When using an overlay gateway, proxy its HTTP
listener to the agent's private endpoint.

Deleting a VM removes it from the load balancer. If none of its targets has
a private DHCP address, the load balancer returns HTTP 503. The edge ingress
still runs at a single point in the deployment.

## Domain-based SSH on a shared Edge address

For guests that share a single public IPv4 address, an optional TLS listener
routes SSH using the client's TLS server name. Configure a dedicated port,
such as TCP 2443, on the Edge. Its certificate must cover the VM hostnames,
including the full wildcard level used for a region, and be trusted by the
client. Use DNS-only records for the listener. Configure the same port as
`ssh_tls_port` on the Controller.

```json
{
  "ssh_tls": {
    "listen": "0.0.0.0:2443",
    "certificate": "/etc/vmotter/ssh/fullchain.pem",
    "key": "/etc/vmotter/ssh/privkey.pem"
  }
}
```

Once the site configures its listener and public DNS, new VMs launched on
the default shared network receive an SSH route automatically. Internal-only
VMs keep private access. Existing VMs can enable or disable their public route
from Console. The Edge matches the exact TLS server name and uses the VM's
current private lease. The public command appears after the Edge acknowledges
the route.

The Edge terminates TLS. OpenSSH still verifies the guest's SSH host key,
and the guest authenticates the user. This example uses a recent OpenSSL
client.

```sshconfig
Host a1b2c3d4e5f6g7h8.seoul.public.example.com
  User ubuntu
  ProxyCommand openssl s_client -quiet -verify_return_error -verify_hostname %h -servername %h -connect %h:2443
```

After that one-time setup, connect with
`ssh ubuntu@a1b2c3d4e5f6g7h8.seoul.public.example.com`. The Edge accepts only
an enabled exact hostname with a current guest lease. Disabling the route
blocks new connections after reconciliation or expiry. Open SSH sessions
can continue until closed or idle timeout.
