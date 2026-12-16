#!/bin/bash
# Install a prebuilt VMOtter worker on Ubuntu, or prepare just its host metrics.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
fail() { echo "$*" >&2; exit 1; }
[[ $EUID == 0 ]] || fail "Run with sudo."
[[ $# == 1 ]] || fail "Usage: install-worker.sh BINARY | --exporter-only"
if [[ $1 != --exporter-only ]]; then
    [[ -f $1 && -n ${SUDO_USER:-} ]] || fail "Use sudo from the worker SSH account with a Linux binary."
    apt-get update
    apt-get install -y qemu-kvm libvirt-daemon-system libvirt-clients virtinst qemu-utils openssh-server curl
    install -m 0755 "$1" /usr/local/bin/vmotter
    usermod -aG libvirt "$SUDO_USER"
fi
[[ ${VMOTTER_NODE_EXPORTER:-1} != 0 ]] || exit 0

unit=prometheus-node-exporter.service
dir=/etc/systemd/system/$unit.d
config=$dir/50-vmotter.conf
metrics() {
    curl --noproxy '*' --max-time 8 -fsS "http://$1:9100/metrics" |
        awk '/^node_cpu_seconds_total\{/{cpu=1} /^node_memory_MemTotal_bytes /{ram=1} END{exit !(cpu && ram)}'
}
if [[ ! -f $config ]]; then
    if [[ -n $(ss -H -lnt 'sport = :9100') ]]; then
        metrics 127.0.0.1 || fail "Port 9100 is occupied or restricted. Check the existing service or disable exporter management."
        echo "Reusing existing node_exporter."
        exit 0
    fi
    for service in node_exporter.service node-exporter.service "$unit"; do
        [[ $(systemctl show -p LoadState --value "$service") == not-found ]] ||
            fail "Existing $service detected. Restore it or disable exporter management."
    done
fi

# Install the override before apt starts the service for the first time.
listen=127.0.0.1
client=${VMOTTER_METRICS_CONTROLLER:-}
if [[ -n $client ]]; then
    [[ $client =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || fail "Expected a controller IPv4 address."
    if [[ $(stat -fc %T /sys/fs/cgroup) != cgroup2fs ]] ||
        ! grep -qx CONFIG_CGROUP_BPF=y "/boot/config-$(uname -r)"; then
        fail "Remote metrics require cgroup v2 and cgroup BPF."
    fi
    listen=$(ip -4 route get "$client" | awk '/src/{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}')
    [[ $listen =~ ^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.|127\.) ]] ||
        fail "No private management address found."
fi
install -d -m 0755 "$dir"
tmp=$(mktemp "$dir/.vmotter.XXXXXX")
trap 'rm -f "$tmp"' EXIT
cat >"$tmp" <<CONF
[Unit]
After=network-online.target
Wants=network-online.target
[Service]
ExecStart=
ExecStart=/usr/bin/prometheus-node-exporter --web.listen-address=$listen:9100
IPAddressDeny=any
IPAddressAllow=localhost $listen $client
Restart=on-failure
RestartSec=10
CONF
changed=0
if ! cmp -s "$tmp" "$config"; then
    chmod 0644 "$tmp"
    mv "$tmp" "$config"
    systemctl daemon-reload
    changed=1
fi
if [[ ! -x /usr/bin/prometheus-node-exporter ]]; then
    apt-get install -y --no-install-recommends prometheus-node-exporter
    changed=1
fi
if ! systemctl is-enabled --quiet "$unit" || ! systemctl is-active --quiet "$unit"; then
    changed=1
fi
if (( changed )); then
    systemctl enable "$unit"
    systemctl restart "$unit"
    echo "VMOtter exporter updated"
fi
for _ in 1 2 3 4 5; do
    if metrics "$listen"; then echo "Verified node_exporter on $listen:9100"; exit 0; fi
    sleep 1
done
fail "Exporter did not return CPU and memory metrics."
