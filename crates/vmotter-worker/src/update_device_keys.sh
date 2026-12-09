set -eu
umask 077
directory="${HOME:?}/.ssh"
mkdir -p -- "$directory"
exec 9>"$directory/.vmotter-device-keys.lock"
flock -w 5 9

keys="$directory/authorized_keys"
test ! -L "$keys"
previous=0
if [ -f "$keys" ]; then
    previous=$(awk '/^# BEGIN VMOTTER DEVICE KEYS [0-9]+$/ { print $6 }' "$keys")
    previous=${previous:-0}
fi
if [ "$previous" -gt "$generation" ]; then
    exit 0
fi

temporary=$(mktemp "$directory/.vmotter-authorized-keys.XXXXXX")
trap 'rm -f -- "$temporary"' EXIT
if [ -f "$keys" ]; then
    awk '
        /^# BEGIN VMOTTER DEVICE KEYS [0-9]+$/ {
            if (seen++) { invalid = 1; exit }
            managed = 1; next
        }
        /^# END VMOTTER DEVICE KEYS$/ {
            if (!managed) { invalid = 1; exit }
            managed = 0; next
        }
        !managed { print }
        END { if (managed || invalid) exit 1 }
    ' "$keys" > "$temporary"
fi
printf '# BEGIN VMOTTER DEVICE KEYS %s\n' "$generation" >> "$temporary"
