#!/bin/sh
# Build CLI, Master and Edge Debian packages from the same Linux CLI build.
set -eu
if [ "$#" -ne 4 ]; then
    printf '%s\n' 'Usage: build-control.sh VERSION LINUX_CLI DASHBOARD_DIST OUTPUT_DIRECTORY' >&2
    exit 2
fi
version=$1
binary=$2
dashboard=$3
output=$4
dpkg --validate-version "$version"
architecture=$(dpkg --print-architecture)
case "$architecture" in
    amd64) machine='Advanced Micro Devices X86-64' ;;
    arm64) machine='AArch64' ;;
    *) printf 'Unsupported architecture %s\n' "$architecture" >&2; exit 2 ;;
esac
LC_ALL=C readelf -h "$binary" | awk -v expected="$machine" '
    /^  Machine:/ { sub(/^  Machine:[[:space:]]*/, ""); matched = ($0 == expected) }
    END { exit !matched }
'
test -f "$dashboard/index.html"
test -d "$dashboard/assets"
packaging=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
workspace=$(mktemp -d)
trap 'rm -rf -- "$workspace"' EXIT
install -d "$output"

for role in cli master edge; do
    root="$workspace/$role"
    install -d "$root/DEBIAN" "$root/usr/share/doc/vmotter-$role"
    case "$role" in
        cli)
            install -D -m 0755 "$binary" "$root/usr/bin/vmotter"
            install -D -m 0755 "$packaging/../../scripts/observation-identity.py" "$root/usr/bin/vmotter-observation-identity"
            install -D -m 0755 "$packaging/../../scripts/collect-node-logs.py" "$root/usr/bin/vmotter-observation-service"
            install -D -m 0755 "$packaging/../../scripts/monitor-backup.py" "$root/usr/lib/vmotter/postgres-backup"
            install -d "$root/lib/systemd/system" "$root/etc/vmotter/service-observers"
            install -m 0644 "$packaging/vmotter-observation-service@.service" \
                "$packaging/vmotter-observation-service@.timer" \
                "$packaging/vmotter-observation-renew@.service" \
                "$packaging/vmotter-observation-renew@.timer" "$root/lib/systemd/system/"
            dependencies='ca-certificates, libc6, libgcc-s1, openssl, python3'
            description='VMOtter command line tools'
            ;;
        master)
            install -d "$root/etc/vmotter/master" "$root/usr/share/vmotter/dashboard"
            install -D -m 0644 "$packaging/vmotter-master.service" "$root/lib/systemd/system/vmotter-master.service"
            install -m 0644 "$packaging/../systemd/vmotter-postgres-backup.service" \
                "$packaging/../systemd/vmotter-postgres-backup.timer" "$root/lib/systemd/system/"
            install -m 0644 "$dashboard/index.html" "$dashboard/apple-touch-icon.png" \
                "$dashboard/favicon-32.png" "$dashboard/vmotter-mark.png" "$root/usr/share/vmotter/dashboard/"
            cp -R "$dashboard/assets" "$root/usr/share/vmotter/dashboard/"
            service=vmotter-master.service
            dependencies="vmotter-cli (= $version), adduser, openssh-client, openssl, postgresql-client"
            description='VMOtter Master API and dashboard'
            ;;
        edge)
            install -d -m 0750 "$root/etc/vmotter/edge"
            install -d "$root/lib/systemd/system"
            install -m 0644 "$packaging/vmotter-edge.service" "$packaging/vmotter-edge-ssh.service" "$packaging/vmotter-edge.timer" "$root/lib/systemd/system/"
            service=vmotter-edge.timer
            dependencies="vmotter-cli (= $version), curl, nftables, nginx, libnginx-mod-stream"
            description='VMOtter Edge policy reconciliation'
            ;;
    esac
    install -m 0644 "$packaging/../../LICENSE" "$root/usr/share/doc/vmotter-$role/copyright"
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
    if [ "$role" != cli ]; then
        cat >"$root/DEBIAN/postinst" <<POSTINST
#!/bin/sh
set -e
if [ "\$1" = configure ]; then
    if [ "$role" = master ]; then
        adduser --quiet --system --group --no-create-home --home /var/lib/vmotter/master vmotter-master
        chown root:vmotter-master /etc/vmotter/master
        chmod 0750 /etc/vmotter/master
    fi
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload
        if [ "$role" = edge ] && systemctl is-active --quiet vmotter-edge-ssh.service; then
            deb-systemd-invoke try-restart vmotter-edge-ssh.service
        fi
        if systemctl is-active --quiet $service; then
            deb-systemd-invoke try-restart $service
        fi
    fi
fi
POSTINST
        cat >"$root/DEBIAN/prerm" <<PRERM
#!/bin/sh
set -e
if [ "\$1" = remove ] && [ -d /run/systemd/system ]; then
    deb-systemd-invoke stop $service
    if [ "$role" = edge ]; then
        deb-systemd-invoke stop vmotter-edge-ssh.service
    fi
fi
PRERM
        chmod 0755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm"
    fi
    dpkg-deb --root-owner-group --build "$root" "$output/"
done
