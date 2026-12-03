#!/bin/sh
# Build the programs the server turns into ready-to-run installers for each
# site, and put them in the server's download folder.
#
#   scripts/publish-installers.sh --build-host USER@HOST [--upload USER@HOST[:DIR]] [--mac]
#
# The Windows packages and the Linux program are built on a Linux build host
# you can SSH to, so nothing big is built on your own computer. It needs a
# Rust toolchain, the packages in docs/BUILDING.md, `zip`, LLVM (clang, lld)
# and `cargo-xwin` with the two Windows rustup targets. It keeps a copy of the
# source in ~/ferretlink-build and the finished files in ~/installers.
#
# The macOS package can only be built on a Mac: add --mac to build it here
# (it is copied to the build host, and the build folder here is removed).
#
# --upload copies ~/installers from the build host to DIR on the server
# (default /opt/ferretlink/downloads). They are the plain programs: the server
# adds its address and an enrolment key for the chosen site when a technician
# downloads one, or when a client opens a share link.
set -eu
cd "$(dirname "$0")/.."

HOST="" UPLOAD="" MAC=0
while [ $# -gt 0 ]; do
  case "$1" in
    --build-host) HOST="$2"; shift 2 ;;
    --upload) UPLOAD="$2"; shift 2 ;;
    --mac) MAC=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ -n "$HOST" ] || { echo "usage: $0 --build-host USER@HOST [--upload USER@HOST[:DIR]] [--mac]" >&2; exit 2; }

ssh "$HOST" 'mkdir -p ferretlink-build installers'
rsync -a --delete --exclude target --exclude .git --exclude docs/internal ./ "$HOST:ferretlink-build/"
ssh "$HOST" '. "$HOME/.cargo/env" 2>/dev/null
  set -e
  cd ferretlink-build
  for arch in x86_64 aarch64; do
    sh scripts/build-windows-package.sh $arch
    cp target/packages/ferretlink-endpoint-windows-$arch.zip "$HOME/installers/"
  done
  cargo build --locked --release -p ferretlink-service
  cp target/release/ferretlink-service "$HOME/installers/ferretlink-service-linux-$(uname -m)"'

if [ "$MAC" = 1 ]; then
  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  scripts/build-mac-pkg.sh --out "$TMP/FerretLink-macos.pkg"
  scp "$TMP/FerretLink-macos.pkg" "$HOST:installers/"
  rm -rf target
fi

ssh "$HOST" 'ls -l installers'
if [ -n "$UPLOAD" ]; then
  case "$UPLOAD" in *:*) DEST="$UPLOAD" ;; *) DEST="$UPLOAD:/opt/ferretlink/downloads" ;; esac
  ssh "$HOST" "rsync -av --chmod=F644 installers/ '$DEST'/"
fi
