#!/bin/sh
# Build the FerretLink server as a Debian/Ubuntu package (run on Linux, with
# dpkg-deb). Output: target/packages/ferretlink-server_VERSION_ARCH.deb
#
# The package installs the server, a hardened systemd unit and
# /etc/ferretlink/server.env, creates the ferretlink user, and starts it on
# 127.0.0.1:8443. Add Caddy (or any proxy) for HTTPS: see the Caddyfile example
# it installs under /usr/share/doc/ferretlink-server.
set -eu
umask 022
cd "$(dirname "$0")/.."

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
ARCH="$(dpkg --print-architecture)"
cargo build --locked --release -p ferretlink-server -p ferretlink-licence

ROOT="$(mktemp -d)"
chmod 755 "$ROOT"
trap 'rm -rf "$ROOT"' EXIT
install -D -m 0755 target/release/ferretlink-server "$ROOT/usr/bin/ferretlink-server"
install -D -m 0755 target/release/ferretlink-licence "$ROOT/usr/bin/ferretlink-licence"
install -D -m 0644 deploy/debian/ferretlink-server.service "$ROOT/lib/systemd/system/ferretlink-server.service"
install -D -m 0640 deploy/debian/server.env "$ROOT/etc/ferretlink/server.env"
install -D -m 0644 deploy/Caddyfile.public.example "$ROOT/usr/share/doc/ferretlink-server/Caddyfile.public.example"
install -D -m 0644 deploy/Caddyfile.example "$ROOT/usr/share/doc/ferretlink-server/Caddyfile.example"
install -D -m 0644 deploy/README.md "$ROOT/usr/share/doc/ferretlink-server/README.md"
install -D -m 0644 LICENSE "$ROOT/usr/share/doc/ferretlink-server/copyright"
mkdir -p "$ROOT/usr/share/ferretlink/runners" "$ROOT/usr/share/ferretlink/downloads"
mkdir -p "$ROOT/DEBIAN"
for f in postinst prerm postrm; do install -m 0755 "deploy/debian/$f" "$ROOT/DEBIAN/$f"; done
echo /etc/ferretlink/server.env > "$ROOT/DEBIAN/conffiles"
cat > "$ROOT/DEBIAN/control" <<CTL
Package: ferretlink-server
Version: $VERSION
Section: net
Priority: optional
Architecture: $ARCH
Depends: adduser, systemd, ca-certificates
Recommends: caddy
Maintainer: Ferret Link <enquiries@ferretlink.com>
Homepage: https://ferretlink.com
Description: FerretLink remote support server
 Self-hosted server for FerretLink: devices, technicians, remote sessions,
 chat, commands, files and one-time support sessions. Listens on
 127.0.0.1:8443; put HTTPS in front of it.
CTL
mkdir -p target/packages
OUT="target/packages/ferretlink-server_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$ROOT" "$OUT" >/dev/null
sha256sum "$OUT"
echo "wrote $OUT"
