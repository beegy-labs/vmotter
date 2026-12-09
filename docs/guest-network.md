# Guest networks and private DNS

VMOtter connects each VM to an active libvirt network selected in
the worker configuration. The operator configures the Linux bridges,
VXLAN peers, guest DHCP, and routing on the hosts.

## VXLAN

Use a guest subnet separate from the physical LAN. Create a dedicated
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

New instances reserve `<name>.private.<suffix>` at launch. The private
resolver starts returning the address once the VM has a DHCP lease.

## Cloudflare web hostnames

Configure `cloudflare_zone` on the controller after connecting a proxied
wildcard DNS record to a Cloudflare Tunnel that forwards to the Edge Agent
HTTP listener. Use the same zone as the agent's `hostname_suffix`. Keep
the site and administrative console on explicit DNS records.

Enable Cloudflare hostname assignment under **Infrastructure → Domains**.
The launch form then assigns `vm-<name>.<zone>` alongside the private name.
Choose **Publish a web service on HTTPS** at launch and enter the guest's
HTTP port to install the route. The forwarding target follows the active
DHCP address. Deleting the instance removes its route. Hostnames without
an active route return HTTP 404 from the shared edge.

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
