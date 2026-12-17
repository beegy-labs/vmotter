# Cilium Gateway pilot

The platform operator creates one shared Gateway. The project deployer creates HTTPRoutes for assigned hostnames and points them at Services in its namespace. The Gateway Service uses a Kubernetes-assigned NodePort in the platform namespace. The project keeps its existing limit of zero NodePort Services.

The original pilot used Kubernetes 1.34, [Gateway API 1.4.1 standard CRDs](https://github.com/kubernetes-sigs/gateway-api/releases/tag/v1.4.1), and Cilium 1.19.4 with kube-proxy replacement, L7 proxy, and Gateway API enabled. Verify that `ciliumgatewayclassconfigs.cilium.io` is registered. If the cluster does not include it, use the [CRD shipped with Cilium 1.19.4](https://github.com/cilium/cilium/blob/v1.19.4/pkg/k8s/apis/cilium.io/client/crds/v2alpha1/ciliumgatewayclassconfigs.yaml). Use the cluster's established provisioning workflow for an existing installation.

The current VMOtter pilot has been exercised with Kubernetes 1.38.0,
Cilium 1.19.4 and Gateway API 1.4.1 in a disposable libvirt installation.
Kubernetes 1.34 has reached end of life. Check both the
[Kubernetes release lifecycle](https://kubernetes.io/releases/) and
[Cilium's Kubernetes compatibility matrix](https://docs.cilium.io/en/stable/network/kubernetes/compatibility/)
before choosing versions for a deployment. Kubernetes 1.38 is outside the
published Cilium matrix checked for this pilot. The lab verifies VMOtter's
paths for this combination. Verify Gateway admission, the assigned NodePort,
internal Pod traffic and a response through Edge before publishing a
hostname in a new installation.

In an isolated cluster, apply the project access manifest, platform gateway, and route permissions.

```sh
kubectl apply --server-side -f examples/kubernetes-project/access.yaml
kubectl apply --server-side -f examples/kubernetes-project/gateway/platform.yaml
kubectl apply --server-side -f examples/kubernetes-project/gateway/project-routes.yaml
kubectl wait --for=condition=Accepted gatewayclass/vmotter-private-nodeport --timeout=60s
kubectl -n vmotter-gateway wait --for=condition=Accepted gateway/project-default --timeout=60s
```

Use the project kubeconfig to create the two backends and routes. The CiliumNetworkPolicy allows the ingress proxy to connect to labelled workloads on port 8080. The backends require a node labelled `vmotter.io/worker-group=default`.

```sh
kubectl --kubeconfig ./vmotter-project.kubeconfig apply -f examples/kubernetes-project/gateway/demo.yaml
kubectl --kubeconfig ./vmotter-project.kubeconfig get httproute web api
kubectl -n vmotter-gateway get service cilium-gateway-project-default
```

With Cilium 1.19.4 and a NodePort Service, the Gateway may report Programmed=False with AddressNotAssigned even when the local listener is serving. Verify the Gateway and HTTPRoute conditions, the Gateway-owned Service and its assigned NodePort, and the actual HTTP response. Treat public reachability as a separate test.

From a host that can reach the worker network, use the same node address and assigned NodePort for both requests and inspect the backend name.

```sh
curl --fail --header 'Host: web.apps.example.net' "http://${worker_address}:${assigned_node_port}/hostname"
curl --fail --header 'Host: api.apps.example.net' "http://${worker_address}:${assigned_node_port}/hostname"
```

Keep this NodePort on the worker network. Public DNS and TLS termination depend on the VMOtter Edge integration.

## Discover the Gateway from VMOtter

Install [edge-reader.yaml](edge-reader.yaml) through the cluster configuration workflow before enabling or upgrading Gateway discovery. Issue a client kubeconfig for the Kubernetes identity `vmotter-edge-gateway-reader`. The reader can get the named Gateway and its Service, list HTTPRoutes, Services and EndpointSlices in the default project, and list Nodes to verify worker identity. Keep its kubeconfig on the VMOtter controller.

Use one exact hostname, one HTTPRoute rule and one same-namespace ClusterIP Service backend. The Service needs a Pod selector and an explicit Service port in the backend reference. The controller matches the Service UID and that port to controller-managed IPv4 EndpointSlices. A missing observation or an unverified backend produces an empty upstream and HTTP 503.

Add this top-level stanza to the controller configuration after configuring the existing worker cluster, DHCP lease file, and Edge credential.

```json
{
  "project_gateway": {
    "reader_kubeconfig": "/etc/vmotter/project-gateway-reader.kubeconfig",
    "hostnames": ["web.apps.example.net", "api.apps.example.net"]
  }
}
```

The exact hostnames must match the Route admission configuration and the Edge's allowed hostname suffix. The VMOtter controller returns these routes in the Edge snapshot after matching the worker's Kubernetes UID and libvirt VM ID to a current, unambiguous DHCP lease. The configured Gateway names are reserved against new VM and load-balancer routes. If an existing rule already occupies a name, choose another name or remove the conflict before provisioning the Gateway. The controller removes discovered routes from the next successful policy response when it cannot verify Gateway state. When a route exists without an eligible worker address, its empty upstream returns HTTP 503 after Edge applies the snapshot.

Accepted routes also need at least one ready EndpointSlice address for a referenced Service before they receive worker targets. When none are ready, or the EndpointSlices cannot be read, the Edge returns HTTP 503 for that route and preserves its DNS record while the route remains assigned.

Gateway routes use a short validity interval. The controller caps the interval at 60 seconds from its observation bucket and shortens it to the earliest selected DHCP lease expiry. An Edge that supports validity checks evaluates this interval in Nginx for each new request. After the interval ends it returns 503 for the Gateway hostname, even if the Edge process cannot fetch a new policy. Existing manual routes continue to use their own lifecycle. Keep the controller and Edge clocks synchronized.

Upgrade the Edge before enabling project Gateway discovery. Older agents continue to receive the original policy without the discovered paths. Lease changes observed after a successful poll are reflected in the next snapshot. Expiry checks do not terminate requests that already reached an upstream.

## Publish approved routes through the existing guest tunnel

Set `project_gateway.tunnel_id` to the UUID of the Cloudflare Tunnel already connected to the VMOtter Edge HTTP listener. Configure the selected Cloudflare DNS zone and the existing controller credential key. Use first-level names such as `web-apps.example.net` in a full Cloudflare zone, and update the Gateway listener hostname, Route admission allowlist, demo Route hostnames, and controller hostname list together.

The controller offers each Gateway snapshot with an ID. The Edge returns the ID after Nginx and forwarding rules apply successfully. Only a current, successfully applied snapshot can add or remove Gateway DNS records. If confirmation is missing or expired, the controller leaves existing Gateway DNS records untouched. A confirmed removal deletes only records owned by VMOtter's Gateway DNS integration. An unrelated record at the same name remains untouched.

Published records are proxied CNAMEs to the configured tunnel. Client TLS uses the certificate on Cloudflare's public edge. The Tunnel still forwards to the existing local HTTP listener. Verify a newly configured hostname from outside the cluster with HTTPS and check that the expected backend responds. A pre-existing wildcard can continue resolving a removed exact name. In that case, the removed VMOtter route returns the default response rather than serving the previous backend. To uninstall the feature, withdraw its Routes and let Edge acknowledge the empty policy before removing the tunnel setting.

See [Cloudflare Tunnel DNS](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/routing-to-tunnel/dns/) and the [Universal SSL coverage rules](https://developers.cloudflare.com/ssl/edge-certificates/universal-ssl/limitations/).

## Publish approved routes directly through Edge

With Edge terminating public HTTPS, set `project_gateway.public_dns_region`
to the DNS region configured in **Admin → Domains**. Choose one publication
mode per installation and omit `tunnel_id` for direct HTTPS. For example,
use `"public_dns_region": "seoul"` and set the Seoul public IPv4 address in
Admin. The Controller uses that address for the Gateway's exact DNS-only A
records. The rest of the region's wildcard DNS stays shared with other
VMOtter services.

Edge must accept traffic from public TCP 443 and have a publicly trusted
certificate covering every published Gateway hostname. For
`app.seoul.public.example.net`, use that exact DNS name or a certificate
covering `*.seoul.public.example.net`. For each successful HTTPS policy
application, Edge confirms the Gateway routes to Controller. Controller
waits for that confirmation before syncing DNS. Removing the region's public
IPv4 address withdraws VMOtter-owned direct Gateway records when Edge has
confirmed its policy. Existing records owned by other users or tools are
preserved.

[Cloudflare proxy status and certificate coverage](https://developers.cloudflare.com/dns/manage-dns-records/how-to/create-subdomain/)

## Diagnose a hostname

Open **Connectivity** in Console or Admin and select a hostname. The page shows Route acceptance, the number of ready backend addresses reported by EndpointSlices, the availability of a Gateway-owned NodePort, and eligible worker targets. It compares the current target sockets with the most recent matching Edge acknowledgment. A missing EndpointSlice observation is shown as unknown. The page timestamps the observation and retains the last result if a refresh fails.

Managed DNS reports whether the last Cloudflare sync confirmed the record. That result and the Edge acknowledgment describe separate stages. Open the HTTPS link to verify public TLS and application responses from your browser.

## Pilot with a managed VMOtter data subnet

Use a disposable cluster for the first dual-NIC workers. Register the VPC and
subnet in Admin, allocate its VNI, and reserve the underlay, management, Pod,
and Service CIDRs before allowing placement. Prepare the Edge and Worker
overlay using the measured profile. Record the smallest effective MTU on the
actual Cilium transport path. VMOtter passes the observed VXLAN MTU into
the guest's data NIC configuration. Apply the Cilium MTU appropriate for the
interface used by its tunnel and verify it from inside a Pod.

Apply the IPv4 VXLAN overhead for each encapsulation traversed by the same
packet. An inner Cilium tunnel over a 1450-byte VMOtter VXLAN path has a
1400-byte budget. With the Cilium tunnel on a separate 1500-byte management
path, the same Cilium encapsulation has a 1450-byte budget. In the verified
libvirt pilot the latter topology yielded a 1450-byte Cilium endpoint MTU.
Check the route to each Kubernetes Node InternalIP inside the guest and
compare its effective MTU with the endpoint MTU from a Pod. Use two Pods on
different nodes and a non-fragmenting probe in a test environment when
qualifying a new encapsulation or underlay. If either path MTU changes,
recheck both Pod traffic and the Edge-to-Gateway path.


Configure the Worker setting `management_network` with an isolated libvirt
network reachable by Controller SSH and the VKS control plane. The management
NIC accepts a DHCP address and DNS, with static routes for off-subnet management
destinations. For a remote API, set the Worker's `management_routes`, for
example `[{"to":"198.51.100.14/32","via":"192.168.20.1"}]`, and include the
destination in `reserved_networks`. Include routes for off-subnet Kubernetes
Node InternalIPs as well as the API endpoint. Cilium uses the Node addresses
for its tunnel peers, which can differ from the API address. The join
preflight checks that both use `management0` with the management DHCP address
as the source. The data NIC receives the default
route only when that subnet's Edge advertises Internet access. Boot can
proceed if data DHCP is unavailable. Before joining, the Controller requires
a current Edge lease and checks that the guest's `data0` address matches its
IPAM reservation. Set the Controller's `vks_management_leases` to the
authoritative DHCP lease file for the management network. For libvirt-managed
DHCP on the Controller host, use its bridge status file, such as
`/var/lib/libvirt/dnsmasq/virbr-vks.status`. A standalone dnsmasq lease file
is also supported. The Controller
marks the managed worker ready only while Kubernetes reports a single IPv4
`InternalIP` that matches the current management lease. Use
`managed_subnets` with an `overlay_interface` and list
the subnet in `edge_dhcp_subnets`. The Console worker group creation screen
offers eligible subnets that already have a VNI. The chosen subnet and Worker
persist through scaling and replacement. Before moving a published Gateway
route, the Controller waits for Edge to acknowledge the replacement worker
as a target. The replacement gets priority in the bounded Edge target list.
The old VM is eligible for deletion once Edge confirms that the previous
address is absent, its TCP connections have closed, and the affected routes
still contain the replacement. If the report expires during the drain,
deletion retries automatically after the next valid acknowledgement. IPAM
releases the address separately after NIC removal and Edge withdrawal checks.
Upgrade Edge and Worker with Controller for this sequence.

If kubeadm is interrupted, Controller retries only bootstrap files associated
with the same managed VM and cluster CA. It checks the CA before reusing it
and preserves an existing kubelet identity when starting the service again.
Files from a different VM or cluster require operator investigation.
[Kubeadm join preflight checks](https://github.com/kubernetes/kubernetes/blob/v1.38.0/cmd/kubeadm/app/preflight/checks.go#L1021-L1047)

Include `cri-tools` in the worker image so `node-servant` can restart containers
after conversion. With containerd 2.2.1 and OpenYurt 1.7.0, the tested worker
image uses cri-tools 1.37.0. cri-tools 1.38.0 can emit a CRI fallback message
alongside its JSON output, which can break node-servant's parser. The worker
preflight checks this command before joining. Kubernetes stays at 1.38.0.
On OpenYurt 1.7.0, check that the installation includes the YurtHub
configuration and its Kubernetes read permissions. A worker can be Ready
in Kubernetes while the OpenYurt conversion still fails with an authorization
error. VMOtter waits for OpenYurt before enabling project placement. Check
the worker's node-servant job and YurtHub authorization if Console reports
a conversion failure.
[OpenYurt chart packaging issue](https://github.com/openyurtio/openyurt/issues/2716)

From the internal network screen in Admin, download the Cilium profile for
the registered subnet. The download includes the per-node profile and the
project workload guard. Deploy both and [cilium-reader.yaml](cilium-reader.yaml)
through the cluster configuration workflow. The profile selects the exact
`vmotter.io/vks-subnet` label that VMOtter adds during worker join. It limits
Cilium NodePort addresses to the subnet's data CIDR, authorizes IPv4 masquerading, and keeps both guest NICs
available to Cilium. The profile pins Cilium's direct-routing device to the
management NIC and limits the Gateway listener addresses to the data subnet.
The workload guard denies access to node identities,
reserved network ranges, and other project namespaces. The existing project
policies govern DNS and approved internet access. The controller checks the installed profile before admission
and when selecting live Gateway targets. Overlapping per-node overrides of
those settings prevent publication. Existing workers using the original
network do not require this profile. Replace experimental dual-NIC workers
that joined before VMOtter supplied the subnet label and data-only default route.

[Cilium applies per-node settings on agent startup](https://docs.cilium.io/en/stable/configuration/per-node-config/).
Regenerate older subnet profiles that omit the management routing device.
Verify Cilium's effective agent settings after starting the managed workers.
Ensure other Cilium overrides and any kube-proxy installation do not publish
the NodePort on the management network. The Worker data bridge allows only
the registered Edge IP and MAC to reach the allocated Gateway NodePort.
Test access from Edge and confirm that an ordinary VM, a Pod, and a management
client cannot reach the NodePort directly. Project access in the existing
example is pinned to the `default` worker group.

Use the managed data subnet in a single VPC. Confirm DHCP renewal, kubelet
management reachability, peer Cilium traffic, Gateway traffic, and Pod egress
isolation in the disposable cluster before wider use. Keep retired addresses
held until the Edge confirms DHCP withdrawal and connection cleanup. See
[managed Edge gateway](../../managed-edge/README.md) for the Edge prerequisites.


## Dedicated VPC Gateways

To publish a service in a project VPC, first approve that VPC in
`project_access.worker_vpcs` and install its managed subnet profile. Add the
VPC UUID and an exact public hostname to `project_gateway.vpcs` in the existing
Controller configuration. Keep distinct names for the shared Gateway and each
VPC. The existing shared `hostnames` array can be empty when using dedicated
Gateways only.

```json
{
  "project_gateway": {
    "reader_kubeconfig": "/etc/vmotter/vks-gateway-reader.conf",
    "hostnames": [],
    "vpcs": {
      "a6000000-0000-4000-8000-000000000001": "web.apps.example.net"
    }
  }
}
```

Install the shared GatewayClass and reader prerequisites above. Download the
VPC policy bundle again from **Admin → Network → VPC** and install it through
the cluster's configuration workflow. It includes the VPC Gateway, the
scoped reader roles, and the admission and ingress policies for its workload
namespace. Keep the reader credential bound to `vmotter-edge-gateway-reader`.
If the installation uses a Cloudflare tunnel, use the existing
`project_gateway.tunnel_id` configuration. Otherwise point the exact name at Edge and configure the
[Edge HTTPS listener](../../managed-edge/README.md#direct-https-on-edge) with
a certificate that covers it.

In Console, select the VPC under **VKS → kubectl** to copy the assigned URL
and download a matching HTTPRoute example. Change its backend name and
Service port to match the namespace's ClusterIP service. Label the serving
Pods `vmotter.io/gateway-backend: "true"` and set the Service target port to
TCP 8080. Apply the route with the project kubeconfig. To verify a service,
check the current Gateway and HTTPRoute conditions, a ready EndpointSlice,
the Edge acknowledgement in Console, and an HTTPS request from outside the
cluster. Cilium releases that require a load-balancer address for the Gateway
can report `AddressNotAssigned` for this NodePort design. The Controller
accepts that specific condition only for a current, accepted dedicated Gateway
with its verified NodePort. [Cilium 1.19 Gateway reconciliation](https://github.com/cilium/cilium/blob/v1.19.4/operator/pkg/gateway-api/gateway_reconcile.go)

The Controller only offers the route while the installed Gateway matches the
assigned namespace and hostname and the Cilium-owned NodePort is current.
Eligible targets have a verified data lease, the matching project and VPC
labels, and a ready worker. The Edge acknowledgement indicates that the
current route has targets. Check public DNS and TLS separately.
