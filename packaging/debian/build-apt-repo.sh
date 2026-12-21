#!/bin/sh
# Create a signed, local APT repository. Publish only the completed directory.
set -eu
if [ "$#" -lt 3 ]; then
    printf '%s\n' 'Usage: build-apt-repo.sh NEW_DIRECTORY SIGNING_FINGERPRINT FILE.deb...' >&2
    exit 2
fi
destination=$1
fingerprint=$2
shift 2
case "$fingerprint" in
    ''|*[!0-9A-Fa-f]*) printf '%s\n' 'Use the signing key fingerprint' >&2; exit 2 ;;
esac
case "${#fingerprint}" in 40|64) ;; *) exit 2 ;; esac
parent=$(CDPATH='' cd -- "$(dirname -- "$destination")" && pwd)
destination="$parent/$(basename -- "$destination")"
test ! -e "$destination"
test ! -L "$destination"
root=$(mktemp -d "$parent/.vmotter-apt.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
for package do
    architecture=$(dpkg-deb -f "$package" Architecture)
    case "$architecture" in arm64|amd64) ;; *) exit 2 ;; esac
    output="$root/pool/$architecture"
    install -d "$output" "$root/dists/stable/main/binary-$architecture"
    name=$(dpkg-deb -f "$package" Package)
    version=$(dpkg-deb -f "$package" Version)
    case "$name" in vmotter-cli|vmotter-master|vmotter-edge|vmotter-node|vmotter-monitor) ;; *) exit 2 ;; esac
    dpkg --validate-version "$version"
    file="$output/${name}_${version}_${architecture}.deb"
    test ! -e "$file"
    install -m 0644 "$package" "$file"
done
(
    cd "$root"
    architectures=
    for architecture in amd64 arm64; do
        if [ -d "pool/$architecture" ]; then
            index="dists/stable/main/binary-$architecture/Packages"
            apt-ftparchive packages "pool/$architecture" > "$index"
            gzip -n -c "$index" > "$index.gz"
            architectures="${architectures:+$architectures }$architecture"
        fi
    done
    apt-ftparchive \
        -o APT::FTPArchive::Release::Origin=VMOtter \
        -o APT::FTPArchive::Release::Label=VMOtter \
        -o APT::FTPArchive::Release::Suite=stable \
        -o APT::FTPArchive::Release::Codename=stable \
        -o "APT::FTPArchive::Release::Architectures=$architectures" \
        -o APT::FTPArchive::Release::Components=main release dists/stable > Release
    mv Release dists/stable/Release
    gpg --batch --local-user "$fingerprint" --output dists/stable/InRelease --clearsign dists/stable/Release
    gpg --batch --local-user "$fingerprint" --armor --output dists/stable/Release.gpg --detach-sign dists/stable/Release
    gpg --batch --export "$fingerprint" > vmotter-archive-keyring.gpg
    gpgv --keyring "$root/vmotter-archive-keyring.gpg" dists/stable/InRelease
)
chmod 0755 "$root"
mv -T --no-clobber -- "$root" "$destination"
test ! -d "$root"
trap - EXIT
