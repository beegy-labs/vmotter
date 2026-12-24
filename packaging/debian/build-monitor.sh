#!/bin/sh
# Package a locally built Linux binary for the build host's Debian architecture.
set -eu
if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
    printf '%s\n' 'Usage: build-monitor.sh VERSION LINUX_BINARY OUTPUT_DIRECTORY [monitor|node]' >&2
    exit 2
fi
version=$1
binary=$2
output=$3
role=${4:-monitor}
case "$role" in
    monitor)
        daemon=vmotter-monitor
        account=vmotter-monitor
        dependencies="vmotter-cli (= $version), adduser, ca-certificates, libc6, libgcc-s1"
        description='Independent VMOtter observation service'
        ;;
    node)
        daemon=vmotter-node-observer
        account=vmotter-node
        dependencies="vmotter-cli (= $version), adduser, ca-certificates, libc6, libgcc-s1, qemu-utils, libvirt-daemon-system, libvirt-clients, virtinst, openssh-server, curl, python3-libvirt"
        description='VMOtter Node observation service'
        ;;
    *) printf 'Unsupported role %s\n' "$role" >&2; exit 2 ;;
esac
dpkg --validate-version "$version"
architecture=$(dpkg --print-architecture)
case "$architecture" in
    amd64) machine='Advanced Micro Devices X86-64'; emulator=qemu-system-x86 ;;
    arm64) machine='AArch64'; emulator=qemu-system-arm ;;
    *) printf 'Unsupported architecture %s\n' "$architecture" >&2; exit 2 ;;
esac
if [ "$role" = node ]; then
    dependencies="$dependencies, $emulator"
fi
LC_ALL=C readelf -h "$binary" | awk -v expected="$machine" '
    /^  Machine:/ { sub(/^  Machine:[[:space:]]*/, ""); matched = ($0 == expected) }
    END { exit !matched }
'
packaging=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
install -d "$output" "$root/DEBIAN" "$root/usr/bin" "$root/lib/systemd/system" \
    "$root/etc/vmotter/$role"
install -m 0755 "$binary" "$root/usr/bin/$daemon"
install -m 0644 "$packaging/$daemon.service" "$root/lib/systemd/system/"
if [ "$role" = monitor ]; then
    install -D -m 0755 "$packaging/../../scripts/monitor-backup.py" "$root/usr/lib/vmotter/monitor-backup"
    install -m 0644 "$packaging/../systemd/vmotter-clickhouse-backup.service" \
        "$packaging/../systemd/vmotter-clickhouse-backup.timer" "$root/lib/systemd/system/"
    install -d "$root/usr/share/vmotter-monitor/sql"
    install -m 0644 "$packaging/../../crates/vmotter-monitor/sql/metrics_v1.sql" \
        "$packaging/../../crates/vmotter-monitor/sql/journal_v1.sql" \
        "$packaging/../../crates/vmotter-monitor/sql/journal_installation_metrics.sql" \
        "$packaging/../../crates/vmotter-monitor/sql/logs_v1.sql" "$root/usr/share/vmotter-monitor/sql/"
else
    install -d "$root/usr/lib/vmotter"
    install -m 0755 "$packaging/../../scripts/collect-node-metrics.py" \
        "$packaging/../../scripts/collect-node-logs.py" "$root/usr/lib/vmotter/"
fi
cat >"$root/DEBIAN/control" <<CONTROL
Package: vmotter-$role
Version: $version
Architecture: $architecture
Maintainer: VMOtter contributors
Section: admin
Priority: optional
Depends: $dependencies
Description: $description
CONTROL
cat >"$root/DEBIAN/postinst" <<POSTINST
#!/bin/sh
set -e
if [ "\$1" = configure ]; then
    adduser --quiet --system --group --no-create-home --home /nonexistent $account
    chown root:$account /etc/vmotter/$role
    chmod 0750 /etc/vmotter/$role
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload
        if systemctl is-active --quiet $daemon.service; then
            deb-systemd-invoke try-restart $daemon.service
        fi
    fi
fi
POSTINST
cat >"$root/DEBIAN/prerm" <<PRERM
#!/bin/sh
set -e
if [ "\$1" = remove ] && [ -d /run/systemd/system ]; then
    deb-systemd-invoke stop $daemon.service
fi
PRERM
chmod 0755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm"
dpkg-deb --root-owner-group --build "$root" "$output/"
