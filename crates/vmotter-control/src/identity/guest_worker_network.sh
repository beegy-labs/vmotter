set -eu
read -r management_mac
read -r management_ip
read -r data_mac
read -r data_ip

address() {
    ip -o -4 address show dev "$1" scope global | awk '{split($4,a,"/"); print a[1]}'
}

test "$management_mac" != "$data_mac"
test "$(cat /sys/class/net/management0/address)" = "$management_mac"
test "$(address management0)" = "$management_ip"

# On first boot dracut can hold the data NIC up before cloud-init renames it.
# Only restore the seeded data link on this unjoined, pinned worker.
profile=/run/systemd/network/10-netplan-data.network
grep -Fxq "PermanentMACAddress=$data_mac" "$profile"
grep -Fxq 'Name=data0' "$profile"
mtu=$(sed -n 's/^MTUBytes=//p' "$profile")
test "$mtu" -ge 576
test "$mtu" -le 65535
if ! test -e /sys/class/net/data0; then
    test -f /run/cloud-init/result.json
    test ! -e /etc/kubernetes/manifests/kube-apiserver.yaml
    test ! -e /etc/kubernetes/kubelet.conf
    test ! -e /etc/kubernetes/bootstrap-kubelet.conf
    dev=
    for nic in /sys/class/net/*; do
        if test "$(cat "$nic/address")" = "$data_mac"; then
            test -z "$dev"
            dev=${nic##*/}
        fi
    done
    test -n "$dev"
    current=$(address "$dev")
    test -z "$current" || test "$current" = "$data_ip"
    ip link set dev "$dev" down
    if ! ip link set dev "$dev" name data0 mtu "$mtu"; then
        ip link set dev "$dev" up
        exit 1
    fi
    ip link set dev data0 up
    networkctl reconfigure data0
fi
test "$(cat /sys/class/net/data0/address)" = "$data_mac"
test "$(cat /sys/class/net/data0/mtu)" = "$mtu"
test "$(address data0)" = "$data_ip"
