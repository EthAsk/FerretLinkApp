#!/bin/sh
# Build FerretLink Console and FerretLink Client, install them in /Applications
# and sign them with a stable local identity, so macOS keeps their permissions
# (Local Network, Screen Recording, Accessibility) across rebuilds.
#
# Signing identity: $FERRETLINK_SIGN_ID, default "FerretLink Local Signing"
# (a self-signed code-signing certificate in the login keychain). Not for
# distribution: other Macs need Developer ID signing and notarisation.
set -eu
cd "$(dirname "$0")/.."
ID="${FERRETLINK_SIGN_ID:-FerretLink Local Signing}"
LSR=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
OUT=target/release/bundle/macos

security find-identity -p codesigning | grep -q "\"$ID\"" || {
  echo "No signing identity \"$ID\" in the keychain." >&2
  exit 1
}

# Optional argument: "console" or "client" to install just that one.
ONLY="${1:-}"
for pair in "endpoint:FerretLink Client:app.ferretlink.endpoint:client" "viewer:FerretLink Console:app.ferretlink.viewer:console"; do
  dir=${pair%%:*}; rest=${pair#*:}; name=${rest%%:*}; rest=${rest#*:}; bid=${rest%%:*}; short=${rest#*:}
  [ -z "$ONLY" ] || [ "$ONLY" = "$short" ] || continue
  (cd "$dir" && cargo tauri build --bundles app)
  osascript -e "quit app \"$name\"" 2>/dev/null || true
  rm -rf "/Applications/$name.app"
  ditto "$OUT/$name.app" "/Applications/$name.app"
  codesign --force --deep --timestamp=none -s "$ID" --identifier "$bid" "/Applications/$name.app"
  # Keep Launchpad to the installed copies only.
  "$LSR" -u "$OUT/$name.app" 2>/dev/null || true
  rm -rf "$OUT/$name.app"
  echo "installed /Applications/$name.app"
done
