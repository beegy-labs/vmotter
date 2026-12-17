set -eu
umask 077

read -r name
read -r vm
read -r fingerprint
identity="$name $vm $fingerprint"
state=/var/lib/vmotter/kubeadm-join-owner
kubeconfig=/etc/kubernetes/kubelet.conf
bootstrap=/etc/kubernetes/bootstrap-kubelet.conf
ca=/etc/kubernetes/pki/ca.crt

# Never repurpose a control plane or a worker owned by another installation.
if test -e /etc/kubernetes/manifests/kube-apiserver.yaml || test -L /etc/kubernetes/manifests/kube-apiserver.yaml; then
    exit 78
fi
if test -L "$state" || { test -e "$state" && test "$(cat "$state")" != "$identity"; }; then
    exit 78
fi
owned_bootstrap() {
    test -f "$state" || grep -Eq -- "--node-labels=vmotter\.io/worker=$vm([,\"[:space:]]|$)" /var/lib/kubelet/kubeadm-flags.env
}

verify_ca() (
    if ! test -f "$ca" || test -L "$ca"; then
        exit 78
    fi
    pubkey=$(mktemp /run/vmotter-worker-ca.XXXXXX)
    trap 'rm -f -- "$pubkey"' EXIT
    openssl x509 -in "$ca" -pubkey -noout > "$pubkey"
    der=$(mktemp /run/vmotter-worker-ca.XXXXXX)
    trap 'rm -f -- "$pubkey" "$der"' EXIT
    openssl pkey -pubin -in "$pubkey" -outform DER > "$der"
    observed=$(sha256sum "$der")
    if test "${observed%% *}" != "$fingerprint"; then
        exit 78
    fi
)

if test -L "$kubeconfig"; then
    exit 78
fi
if test -s "$kubeconfig"; then
    owned_bootstrap || exit 78
    verify_ca
    systemctl enable --now kubelet.service
    exit 0
fi
if test -e "$kubeconfig"; then
    exit 78
fi

set --
if test -e "$bootstrap" || test -L "$bootstrap" || test -e "$ca" || test -L "$ca"; then
    # Older Controller releases had no marker. Recover their incomplete
    # joins only if kubeadm wrote both the VM label and the correct CA.
    owned_bootstrap || exit 78
    if test -L "$bootstrap" || test -L "$ca"; then
        exit 78
    fi
    if test -e "$ca" || ! test -f "$state"; then
        verify_ca
    fi

    systemctl stop kubelet.service
    if test -s "$kubeconfig"; then
        systemctl enable --now kubelet.service
        exit 0
    fi
    # kubeadm overwrites its bootstrap kubeconfig and keeps the verified CA.
    # All other preflight checks still run.
    set -- --ignore-preflight-errors=FileAvailable--etc-kubernetes-bootstrap-kubelet.conf,FileAvailable--etc-kubernetes-pki-ca.crt
fi

install -d -m 0755 /var/lib/vmotter
pending=$(mktemp /var/lib/vmotter/.kubeadm-join-owner.XXXXXX)
trap 'rm -f -- "$pending"' EXIT
printf '%s\n' "$identity" > "$pending"
mv -f -- "$pending" "$state"
f=$(mktemp /run/vmotter-join.XXXXXX)
trap 'rm -f -- "$f"' EXIT
cat > "$f"
timeout 150s kubeadm join --config "$f" "$@"
systemctl enable --now kubelet.service
