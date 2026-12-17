# Cilium Gateway pilot

The platform operator creates one shared Gateway. The project deployer creates HTTPRoutes for assigned hostnames and points them at Services in its namespace. The Gateway Service uses a Kubernetes-assigned NodePort in the platform namespace. The project keeps its existing limit of zero NodePort Services.

The original pilot used Kubernetes 1.34, [Gateway API 1.4.1 standard CRDs](https://github.com/kubernetes-sigs/gateway-api/releases/tag/v1.4.1), and Cilium 1.19.4 with kube-proxy replacement, L7 proxy, and Gateway API enabled. Verify that `ciliumgatewayclassconfigs.cilium.io` is registered. If the cluster does not include it, use the [CRD shipped with Cilium 1.19.4](https://github.com/cilium/cilium/blob/v1.19.4/pkg/k8s/apis/cilium.io/client/crds/v2alpha1/ciliumgatewayclassconfigs.yaml). Use the cluster's established provisioning workflow for an existing installation.

Kubernetes 1.34 has reached end of life. For a new installation, run the pilot
on a supported Kubernetes release using versions of Cilium and Gateway API
verified against that release. Test Gateway admission, the assigned NodePort
and the response through Edge before publishing a hostname.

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

The exact hostnames must match the Route admission configuration and the Edge's allowed hostname suffix. The VMOtter controller returns these routes in the Edge snapshot after matching the worker's Kubernetes UID and libvirt VM ID to a current, unambiguous DHCP lease. Manual Edge routes with the same hostname retain precedence. The controller removes discovered routes from the next successful policy response when it cannot verify Gateway state. When a route exists without an eligible worker address, its empty upstream returns HTTP 503 after Edge applies the snapshot.

Accepted routes also need at least one ready EndpointSlice address for a referenced Service before they receive worker targets. When none are ready, or the EndpointSlices cannot be read, the Edge returns HTTP 503 for that route and preserves its DNS record while the route remains assigned.

Gateway routes use a short validity interval. The controller caps the interval at 60 seconds from its observation bucket and shortens it to the earliest selected DHCP lease expiry. An Edge that supports validity checks evaluates this interval in Nginx for each new request. After the interval ends it returns 503 for the Gateway hostname, even if the Edge process cannot fetch a new policy. Existing manual routes continue to use their own lifecycle. Keep the controller and Edge clocks synchronized.

Upgrade the Edge before enabling project Gateway discovery. Older agents continue to receive the original policy without the discovered paths. Lease changes observed after a successful poll are reflected in the next snapshot. Expiry checks do not terminate requests that already reached an upstream.

## Publish approved routes through the existing guest tunnel

Set `project_gateway.tunnel_id` to the UUID of the Cloudflare Tunnel already connected to the VMOtter Edge HTTP listener. Configure the selected Cloudflare DNS zone and the existing controller credential key. Use first-level names such as `web-apps.example.net` in a full Cloudflare zone, and update the Gateway listener hostname, Route admission allowlist, demo Route hostnames, and controller hostname list together.

The controller offers each Gateway snapshot with an ID. The Edge returns the ID after Nginx and forwarding rules apply successfully. Only a current, successfully applied snapshot can add or remove Gateway DNS records. If confirmation is missing or expired, the controller leaves existing Gateway DNS records untouched. A confirmed removal deletes only records owned by VMOtter's Gateway DNS integration. An unrelated record at the same name remains untouched.

Published records are proxied CNAMEs to the configured tunnel. Client TLS uses the certificate on Cloudflare's public edge. The Tunnel still forwards to the existing local HTTP listener. Verify a newly configured hostname from outside the cluster with HTTPS and check that the expected backend responds. A pre-existing wildcard can continue resolving a removed exact name. In that case, the removed VMOtter route returns the default response rather than serving the previous backend. To uninstall the feature, withdraw its Routes and let Edge acknowledge the empty policy before removing the tunnel setting.

See [Cloudflare Tunnel DNS](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/routing-to-tunnel/dns/) and the [Universal SSL coverage rules](https://developers.cloudflare.com/ssl/edge-certificates/universal-ssl/limitations/).

## Diagnose a hostname

Open **Connectivity** in Console or Admin and select a hostname. The page shows Route acceptance, the number of ready backend addresses reported by EndpointSlices, the availability of a Gateway-owned NodePort, and eligible worker targets. It compares the current target sockets with the most recent matching Edge acknowledgment. A missing EndpointSlice observation is shown as unknown. The page timestamps the observation and retains the last result if a refresh fails.

Managed DNS reports whether the last Cloudflare sync confirmed the record. That result and the Edge acknowledgment describe separate stages. Open the HTTPS link to verify public TLS and application responses from your browser.
