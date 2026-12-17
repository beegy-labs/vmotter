# Trusted IPv4 Worker overlay

Reserve a VNI for a managed subnet in Admin. On each Worker, use the same VNI
and UDP port, its own address on the directly attached trusted underlay, and
the other approved Workers as unicast peers.

```json
{
  "vni": 4096,
  "bridge": "vmo_lab",
  "interface": "vmx_lab",
  "underlay": "enp2s0",
  "local": "192.168.10.11",
  "port": 4789,
  "peers": ["192.168.10.12"],
  "cilium": "vxlan"
}
```

Run `sudo vmotter vxlan-overlay --profile /etc/vmotter/overlay-lab.json --check`
before attaching any production VM. The check reads each underlay route and
requires an IPv4 Don't Fragment probe to succeed at that path's interface or
route MTU. It combines that limit with the existing bridge limit and reports
both the VM link budget and the Pod budget. It also checks that an existing
VXLAN still uses the configured underlay. The Controller includes the
subnet's reserved VNI in its bridge policy so the Worker can reject a
different installed VNI. Update Controller and Workers together when using
this policy. Specify `native` when the Cilium path carries no second
encapsulation. Leave `cilium` out for VM-only networks.

Run the same command without `--check` to create the dedicated VXLAN interface
and explicit flood entries. Reapply the same profile with a systemd oneshot
after the bridge and routed underlay are ready on reboot. The command owns
only the named VXLAN interface and its VNI-specific nftables table. Its peer
filter does not replace per-VM ingress and egress policy. Do not use a public
network or connect a production subnet before verifying its port policy.
