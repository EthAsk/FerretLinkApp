#!/bin/sh
# Build the one-time support tool ("runner") for a platform, as the zip the
# server hands out from its support page. The server adds the settings file
# (server address and the one-time code) to the zip when someone downloads it.
#
#   scripts/build-runner.sh windows-x86_64|windows-aarch64|macos|linux-x86_64
#
# Output: target/runners/PLATFORM.zip. Copy these to the server's runner folder
# (/opt/ferretlink/runners, or FERRETLINK_RUNNER_DIR). Programs you build
# yourself aren't code-signed; paid licences include signed builds.
set -eu
cd "$(dirname "$0")/.."
PLATFORM="${1:-}"
OUT="$PWD/target/runners"
mkdir -p "$OUT"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

case "$PLATFORM" in
  windows-x86_64|windows-aarch64)
    ARCH="${PLATFORM#windows-}"
    TARGET="$ARCH-pc-windows-msvc"
    command -v brew >/dev/null && PATH="$(brew --prefix llvm)/bin:$PATH"
    cargo xwin build --locked --release --target "$TARGET" -p ferretlink-endpoint
    cp "target/$TARGET/release/ferretlink-endpoint.exe" "$STAGE/FerretLink Support.exe"
    ;;
  macos)
    # One universal-looking name; built for the machine you build on.
    (cd endpoint && cargo tauri build --bundles app)
    ditto "target/release/bundle/macos/FerretLink Client.app" "$STAGE/FerretLink Support.app"
    # Keep Launchpad to the installed apps: forget the build copy.
    LSR=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
    "$LSR" -u "target/release/bundle/macos/FerretLink Client.app" 2>/dev/null || true
    rm -rf "target/release/bundle/macos/FerretLink Client.app"
    PLATFORM="macos-$(uname -m | sed s/arm64/aarch64/)"
    ;;
  linux-x86_64)
    cargo build --locked --release -p ferretlink-endpoint
    cp target/release/ferretlink-endpoint "$STAGE/ferretlink-support"
    chmod 755 "$STAGE/ferretlink-support"
    ;;
  *) echo "usage: $0 windows-x86_64|windows-aarch64|macos|linux-x86_64" >&2; exit 2 ;;
esac

ZIP="$OUT/$PLATFORM.zip"
rm -f "$ZIP"
# ditto keeps a Mac app's permissions and links; zip -X is fine for single files.
if [ -d "$STAGE/FerretLink Support.app" ]; then
  (cd "$STAGE" && ditto -c -k --keepParent "FerretLink Support.app" "$ZIP")
else
  (cd "$STAGE" && zip -qX "$ZIP" ./*)
fi
shasum -a 256 "$ZIP"
echo "wrote $ZIP"
