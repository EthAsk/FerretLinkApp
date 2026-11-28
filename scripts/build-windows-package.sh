#!/bin/sh
# Build the Windows endpoint package on a Mac: the service, the tray app and
# install.ps1 in one zip, for deployment by RMM. Needs the tools in
# docs/BUILDING.md. The programs aren't code-signed yet.
#
#   scripts/build-windows-package.sh [x86_64|aarch64]   (default x86_64)
set -eu
cd "$(dirname "$0")/.."

ARCH="${1:-x86_64}"
case "$ARCH" in x86_64|aarch64) ;; *) echo "architecture must be x86_64 or aarch64" >&2; exit 2 ;; esac
TARGET="$ARCH-pc-windows-msvc"
# LLVM (clang-cl, lld-link) from Homebrew if it is there, else whatever is on PATH.
command -v brew >/dev/null && PATH="$(brew --prefix llvm)/bin:$PATH"

cargo xwin build --locked --release --target "$TARGET" -p ferretlink-service -p ferretlink-endpoint

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp "target/$TARGET/release/ferretlink-service.exe" "target/$TARGET/release/ferretlink-endpoint.exe" \
   deploy/windows/install.ps1 "$STAGE/"
mkdir -p target/packages
OUT="$PWD/target/packages/ferretlink-endpoint-windows-$ARCH.zip"
rm -f "$OUT"
(cd "$STAGE" && zip -q "$OUT" ferretlink-service.exe ferretlink-endpoint.exe install.ps1)
shasum -a 256 "$OUT"
