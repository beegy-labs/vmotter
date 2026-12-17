# Managed Edge gateway for existing Linux bridges

Use an Ubuntu Edge with an independently installed dedicated Linux bridge per
subnet. Set the bridge's first usable IPv4 address as its gateway, and configure
routes and MTU before offering the subnet. Install `dnsmasq-base`, `conntrack`,
and `iproute2` on this Edge. Install the supplied
systemd template, create `/etc/vmotter/edge-dhcp`, and reload systemd. The Edge
agent starts each needed unit after installing its forwarding policy. Leave the
units disabled at boot. IPv4 forwarding must already be enabled for internet
egress. Each subnet has independent DHCP, leases and private DNS.

On the Edge, retain the existing guest settings and add the matching subnet
and VPC UUIDs from Admin.

```json
{
  "managed_dnsmasq": true,
  "managed_subnets": {
    "3864c2c2-4955-4f98-864a-dd1996716bea": {
      "vpc": "eaca4fdd-a784-4f72-83dc-d2197c9b58e7",
      "network": "172.30.2.0",
      "prefix": 24,
      "interface": "vmo_edge",
      "internet": false
    }
  }
}
```

Set `edge_dhcp_subnets` in the Controller to the subnet UUIDs owned by that
Edge and configure `reserved_networks` with the installation's actual
infrastructure and Kubernetes CIDRs. To enable internet routing for a subnet,
set `internet` and provide `resolvers` with any approved upstream DNS addresses.
The agent rejects overlapping or mismatched ranges and uses only ports explicitly
reserved by the Controller. For enabled subnets, the Worker bridge forwards
the reserved guest IP and MAC to the registered Edge next hop. The Edge
applies the Internet decision, masks those sources with NAT, and excludes
non-Internet ranges and the Controller's registered infrastructure prefixes.
A subnet may have only one DHCP owner. Keep
single-Worker isolated DHCP on separate subnets.

Confirm the reserved guest address, DNS answer, permitted egress and blocked
cross-subnet traffic from test guests before attaching a production network.
The first Edge-managed configuration consumes existing reserved ports. It
does not move existing VM interfaces or connect Linux bridges across Workers.


Retired ports stay reserved for at least the DHCP lease lifetime (one hour).
The Controller sends a withdrawal for the exact retired port and address.
Before acknowledging the withdrawal, the Edge applies the new DHCP, proxy and
firewall configuration, checks that the old lease and local TCP sockets have
drained, and removes any remaining matching IPv4 conntrack entries. If the
Edge cannot complete a check, the address stays reserved and the Controller
offers it again. Unrelated connection entries are preserved.

## Direct HTTPS on Edge

Add an `https` listener to terminate public VM and VKS HTTPS directly on
Edge. Use an existing certificate chain and its private key. This example
keeps the HTTP listener on loopback for any local reverse proxy.

```json
{
  "listen": "127.0.0.1:8087",
  "https": {
    "listen": "0.0.0.0:443",
    "certificate": "/etc/vmotter/tls/fullchain.pem",
    "key": "/etc/vmotter/tls/privkey.pem"
  }
}
```

Point the public hostname at the Edge address. The Edge checks the leaf
certificate's DNS SANs for each public HTTP or load balancer hostname before
applying routes. A regional wildcard such as `*.seoul.public.example.net`
covers `web.seoul.public.example.net`. Include the names or regional
wildcards you plan to serve in the certificate. Use a different listening
port for SSH over TLS and for the Kubernetes API stream. Keep the key
restricted to the account that starts Nginx. An updated certificate chain is
loaded during the next successful Edge reconciliation.
[RFC 9525](https://www.rfc-editor.org/rfc/rfc9525.html)

To publish VKS Gateway DNS-only records using the regional public IPv4
defined in Admin, see [direct Gateway DNS publication](../kubernetes-project/gateway/README.md#publish-approved-routes-directly-through-edge).

An Edge that already receives HTTP from Cloudflare Tunnel can keep its
existing HTTP listener and omit `https`.
