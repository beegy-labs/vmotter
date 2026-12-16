set -eu
account=$1
description=$2
IFS= read -r password

entry=$(getent passwd "$account" || true)
if [ -z "$entry" ]; then
    useradd --create-home --shell /bin/bash --groups sudo --comment "$description" "$account"
else
    test "$(printf '%s' "$entry" | cut -d: -f5)" = "$description"
fi

config=/etc/ssh/sshd_config
backup=$(mktemp)
cp "$config" "$backup"
committed=no
trap '
    if [ "$committed" = no ]; then
        chage -E 1 "$account" || true
        cp "$backup" "$config"
    fi
    rm -f "$backup"
' EXIT

sed '/^# BEGIN VMOtter password access$/,/^# END VMOtter password access$/d' "$backup" > "$config"
cat >> "$config" <<EOF

# BEGIN VMOtter password access
Match User $account
    PasswordAuthentication yes
    PubkeyAuthentication no
    KbdInteractiveAuthentication no
    AuthenticationMethods password
# END VMOtter password access
EOF
/usr/sbin/sshd -t
effective=$(/usr/sbin/sshd -T -C "user=$account,host=localhost,addr=127.0.0.1")
printf '%s\n' "$effective" | grep -qx 'usepam yes'
printf '%s\n' "$effective" | grep -qx 'authenticationmethods password'
printf '%s\n' "$effective" | grep -qx 'passwordauthentication yes'

# Keep the account closed until the forced password change is in effect.
chage -E 1 "$account"
printf '%s:%s\n' "$account" "$password" | chpasswd
unset password
chage -d 0 -m 0 "$account"
systemctl reload ssh.service
chage -E -1 "$account"
committed=yes
