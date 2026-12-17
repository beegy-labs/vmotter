# Kubernetes project access

This example prepares the default personal project. The controller downloads a short-lived kubeconfig for the project through its authenticated Console. Users manage their deployments with kubectl, Helm, or a GitOps client.

Install [access.yaml](access.yaml) through the cluster's configuration workflow. Use server-side apply for an isolated test cluster because the namespace controller also creates the default ServiceAccount. A managed worker must already carry the label `vmotter.io/worker-group=default`.

For a new Kubernetes v1.38.0 cluster, provision an explicit v1.38.0 worker release and select its template before creating workers. The VMOtter pilot verified Cilium 1.19.4, OpenYurt 1.7.0 and Gateway API 1.4.1 together on amd64 KVM. This is a tested deployment combination. Check upstream support and repeat the integration checks for other combinations.

Keep the API server's advertised address and certificate name aligned with the API entry point. For Cilium VXLAN, configure each kubelet's node IP to an address that the other nodes can reach. A control plane can advertise the API on a local address while using a reachable private address as its node IP. From a worker pod, check cluster DNS and connect to a Service on the Service port before opening public routes.

Give the controller a separate client kubeconfig for the Kubernetes user `vmotter-project-token-issuer`. Issue that credential through the cluster's certificate workflow. The example RoleBinding grants only TokenRequest on the named deployer account in this namespace. Keep the issuer credential on the controller and rotate it through the site's existing credential workflow.

Add these fields to the controller configuration. Keep the existing worker_cluster settings and choose a server name present in the API server certificate.

```json
{
  "kubernetes_edge": "k8s-edge.example.net:6443",
  "project_access": {
    "issuer_kubeconfig": "/etc/vmotter/project-issuer.kubeconfig",
    "certificate_authority": "/etc/vmotter/cluster-ca.crt",
    "tls_server_name": "api.cluster.example.net"
  }
}
```

In the Console, open Kubernetes workers, then kubectl, and download the project kubeconfig. Keep the downloaded file private. The requested token lifetime is 15 minutes. Download a fresh file after expiration.

Try the example workload with the downloaded file.

```sh
kubectl --kubeconfig ./vmotter-project.kubeconfig apply -f examples/kubernetes-project/demo.yaml
kubectl --kubeconfig ./vmotter-project.kubeconfig rollout status deployment/web
kubectl --kubeconfig ./vmotter-project.kubeconfig delete -f examples/kubernetes-project/demo.yaml
```

Project deployments explicitly select the default worker group. ResourceQuota and LimitRange define the project budget. The example exposes ClusterIP services and permits same-project traffic and cluster DNS. Configure public routing separately through the Gateway integration. Validate NetworkPolicy enforcement with the cluster's CNI before exposing this project outside the personal pilot.

To revoke access, remove the deployer RoleBinding through the cluster's configuration workflow. Remove the issuer RoleBinding or disable project_access to stop new token requests. Kubernetes enforces permissions on new requests and tokens expire. Test existing streams separately for the desired revocation procedure.
