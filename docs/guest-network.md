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

The dashboard only displays a DNS name once the management process
publishes its current address. A temporary loss of access to the lease
file leaves the previous hosts file in place until reconciliation
succeeds.
