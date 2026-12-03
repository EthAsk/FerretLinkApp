#!/bin/sh
# Build FerretLink Client for Linux desktops as a .deb (run on Debian or
# Ubuntu with the build libraries from docs/BUILDING.md, and dpkg-deb).
# It starts in the tray at login, shows the support chat, asks before sharing
# the screen, and connects to your server.
#
#   scripts/build-linux-client-deb.sh --url wss://HOST/agent/ws [--ca server-ca.pem]
#
# --url is written to /etc/ferretlink/client.json, so people just install it and
# enter the enrolment key in its window (or you add --enrol-file to ship none).
# Output: target/packages/ferretlink-client_VERSION_ARCH.deb
set -eu
umask 022
cd "$(dirname "$0")/.."

URL=""; CA=""
while [ $# -gt 0 ]; do
  case "$1" in
    --url) URL="$2"; shift 2 ;;
    --ca) CA="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ -n "$URL" ] || { echo "usage: $0 --url wss://HOST/agent/ws [--ca server-ca.pem]" >&2; exit 2; }
case "$URL" in wss://*) ;; ws://127.0.0.1*|ws://localhost*) ;; *) echo "the address must start with wss://" >&2; exit 2 ;; esac

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
ARCH="$(dpkg --print-architecture)"
cargo build --locked --release -p ferretlink-endpoint

ROOT="$(mktemp -d)"
chmod 755 "$ROOT"
trap 'rm -rf "$ROOT"' EXIT
install -D -m 0755 target/release/ferretlink-endpoint "$ROOT/usr/bin/ferretlink-client"
install -D -m 0644 deploy/linux/ferretlink-client.desktop "$ROOT/usr/share/applications/ferretlink-client.desktop"
install -D -m 0644 deploy/linux/ferretlink-client-autostart.desktop "$ROOT/etc/xdg/autostart/ferretlink-client.desktop"
install -D -m 0644 endpoint/icons/icon.png "$ROOT/usr/share/icons/hicolor/512x512/apps/ferretlink-client.png"
install -D -m 0644 LICENSE "$ROOT/usr/share/doc/ferretlink-client/copyright"
install -d -m 0755 "$ROOT/etc/ferretlink"
if [ -n "$CA" ]; then
  install -m 0644 "$CA" "$ROOT/etc/ferretlink/ca.crt"
  printf '{\n  "url": "%s",\n  "ca_file": "/etc/ferretlink/ca.crt"\n}\n' "$URL" > "$ROOT/etc/ferretlink/client.json"
else
  printf '{\n  "url": "%s"\n}\n' "$URL" > "$ROOT/etc/ferretlink/client.json"
fi
chmod 644 "$ROOT/etc/ferretlink/client.json"
mkdir -p "$ROOT/DEBIAN"
echo /etc/ferretlink/client.json > "$ROOT/DEBIAN/conffiles"
cat > "$ROOT/DEBIAN/control" <<CTL
Package: ferretlink-client
Version: $VERSION
Section: net
Priority: optional
Architecture: $ARCH
Depends: libwebkit2gtk-4.1-0, libgtk-3-0, libayatana-appindicator3-1, libxdo3, ca-certificates
Maintainer: Ferret Link <enquiries@ferretlink.com>
Homepage: https://ferretlink.com
Description: FerretLink Client: remote support for your computer
 Support chat and screen sharing with your IT support team. It asks before
 sharing your screen and shows when a session is live.
CTL
mkdir -p target/packages
OUT="target/packages/ferretlink-client_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$ROOT" "$OUT" >/dev/null
sha256sum "$OUT"
echo "wrote $OUT"
