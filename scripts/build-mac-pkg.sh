#!/bin/sh
# Build the macOS installer: FerretLink Client, the FerretLink service and its
# screen agent, set up for one server (and optionally one site's enrolment
# key). Double-click the .pkg to install; it asks for an admin password.
#
#   scripts/build-mac-pkg.sh --url wss://HOST/agent/ws [--ca server-ca.pem]
#                            [--enrol KEY] [--out FerretLink.pkg]
#
# Signing: $FERRETLINK_SIGN_ID (default "FerretLink Local Signing", only
# trusted on the Mac that made it). For other Macs use a "Developer ID
# Application" identity, and $FERRETLINK_PKG_SIGN_ID ("Developer ID
# Installer") to sign the package, then notarise it.
#
# The enrolment key is written into the package's install script, so treat
# a package built with --enrol like the key itself (it's single-site and
# expires; revoke it in the Console if a package goes astray).
set -eu
cd "$(dirname "$0")/.."

URL="" CA="" ENROL="" OUT="FerretLink.pkg"
while [ $# -gt 0 ]; do
  case "$1" in
    --url) URL="$2"; shift 2 ;;
    --ca) CA="$2"; shift 2 ;;
    --enrol) ENROL="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
# Without --url the package only installs the files; the per-site installer
# the server hands out runs `install --url ... --enrol ...` afterwards.
case "$URL" in ""|wss://*/agent/ws) ;; *) echo "--url must look like wss://HOST/agent/ws" >&2; exit 2 ;; esac
[ -z "$CA" ] || [ -f "$CA" ] || { echo "no such file: $CA" >&2; exit 2; }

ID="${FERRETLINK_SIGN_ID:-FerretLink Local Signing}"
PKG_ID="${FERRETLINK_PKG_SIGN_ID:-}"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
LSR=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
security find-identity -p codesigning | grep -q "\"$ID\"" || { echo "No signing identity \"$ID\"." >&2; exit 1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/root"
SUPPORT="$ROOT/Library/Application Support/FerretLink"
mkdir -p "$ROOT/Applications" "$SUPPORT" "$WORK/scripts"

# FerretLink Client (the user's chat window and prompts).
(cd endpoint && cargo tauri build --bundles app)
ditto "target/release/bundle/macos/FerretLink Client.app" "$ROOT/Applications/FerretLink Client.app"
"$LSR" -u "target/release/bundle/macos/FerretLink Client.app" 2>/dev/null || true
rm -rf "target/release/bundle/macos/FerretLink Client.app"
codesign --force --deep --timestamp=none -s "$ID" --identifier app.ferretlink.endpoint "$ROOT/Applications/FerretLink Client.app"

# The service and screen agent: one binary, in its own app bundle so macOS
# shows "FerretLink Agent" in Screen Recording and Accessibility.
cargo build --release -p ferretlink-service
AGENT="$SUPPORT/FerretLink Agent.app"
mkdir -p "$AGENT/Contents/MacOS" "$AGENT/Contents/Resources"
cp target/release/ferretlink-service "$AGENT/Contents/MacOS/ferretlink-service"
ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"
for sz in 16 32 128 256 512; do
  sips -z $sz $sz endpoint/icons/icon.png --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
  sips -z $((sz * 2)) $((sz * 2)) endpoint/icons/icon.png --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$AGENT/Contents/Resources/AppIcon.icns"
cat > "$AGENT/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>app.ferretlink.agent</string>
  <key>CFBundleName</key><string>FerretLink Agent</string>
  <key>CFBundleDisplayName</key><string>FerretLink Agent</string>
  <key>CFBundleExecutable</key><string>ferretlink-service</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
</dict></plist>
PLIST
codesign --force --timestamp=none -s "$ID" --identifier app.ferretlink.agent "$AGENT"

# Install scripts. Arguments are quoted for the shell here, once.
q() { printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"; }
ARGS=""
[ -z "$URL" ] || ARGS="--url $(q "$URL")"
if [ -n "$CA" ]; then
  cp "$CA" "$WORK/scripts/server-ca.pem"
  ARGS="$ARGS --ca \"\$HERE/server-ca.pem\""
fi
[ -z "$ENROL" ] || ARGS="$ARGS --enrol $(q "$ENROL")"
cat > "$WORK/scripts/preinstall" <<'SH'
#!/bin/sh
# Stop a running copy so its files can be replaced.
uid=$(stat -f %u /dev/console)
launchctl bootout "gui/$uid/app.ferretlink.client" 2>/dev/null || true
launchctl bootout "gui/$uid/app.ferretlink.agent" 2>/dev/null || true
launchctl bootout "loginwindow/app.ferretlink.agent" 2>/dev/null || true
launchctl bootout system/app.ferretlink.service 2>/dev/null || true
pkill -x ferretlink-endpoint 2>/dev/null || true
exit 0
SH
cat > "$WORK/scripts/postinstall" <<SH
#!/bin/sh
HERE=\$(cd "\$(dirname "\$0")" && pwd)
exec "/Library/Application Support/FerretLink/FerretLink Agent.app/Contents/MacOS/ferretlink-service" install $ARGS
SH
[ -n "$ARGS" ] || printf '#!/bin/sh\nexit 0\n' > "$WORK/scripts/postinstall"
chmod 755 "$WORK/scripts/preinstall" "$WORK/scripts/postinstall"

# Install exactly where we say: never "update" a copy of an app that
# happens to be somewhere else on the Mac.
pkgbuild --analyze --root "$ROOT" "$WORK/components.plist" >/dev/null
n=$(plutil -extract . raw "$WORK/components.plist" 2>/dev/null || echo 0)
i=0
while [ "$i" -lt "$n" ]; do
  plutil -replace "$i.BundleIsRelocatable" -bool NO "$WORK/components.plist"
  i=$((i + 1))
done
pkgbuild --root "$ROOT" --component-plist "$WORK/components.plist" --scripts "$WORK/scripts" \
  --identifier app.ferretlink.client.pkg --version "$VERSION" --install-location / \
  "$WORK/FerretLink-component.pkg"
if [ -n "$PKG_ID" ]; then
  productbuild --package "$WORK/FerretLink-component.pkg" --sign "$PKG_ID" "$OUT"
else
  productbuild --package "$WORK/FerretLink-component.pkg" "$OUT"
fi
echo "built $OUT"
