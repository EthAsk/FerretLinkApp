# Building

## Server and headless crates (Linux)

```sh
cargo build --release          # default-members: proto, client, server, agent
```

## Packages and installers

- `scripts/build-deb.sh`: the server as a `.deb` (Linux).
- `scripts/publish-installers.sh --build-host USER@HOST [--upload ...] [--mac]`: builds the
  plain Windows, macOS and Linux programs (on a Linux build host, not your own
  computer) and puts them in the server's download folder. From there the Console
  makes a ready-to-run installer per site (key lifetime of your choice, including
  never) and web share links for clients.
- `scripts/build-runner.sh PLATFORM`: the one-time support tool zip
  (`windows-x86_64`, `windows-aarch64`, `macos`, `linux-x86_64`).
- `scripts/build-linux-client-deb.sh --url wss://HOST/agent/ws`: FerretLink
  Client for Linux desktops as a `.deb`.
- Linux desktop build libraries (Debian/Ubuntu): `libwebkit2gtk-4.1-dev
  libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev
  libxcb1-dev libxcb-shm0-dev libxcb-randr0-dev libxcb-xfixes0-dev
  libxcb-shape0-dev libpipewire-0.3-dev libgbm-dev libdbus-1-dev libssl-dev
  libclang-dev pkg-config`.
- Signed builds for the paid edition: build with `FERRETLINK_SIGNED_BUILD=1`.
  Making licences and update lists: `ferretlink-licence` (see its file header);
  the signing keys never go in the repository.

## Desktop apps (macOS host)

```sh
cargo build --release -p ferretlink-viewer -p ferretlink-endpoint
```

### Installing on the Mac you build on

`scripts/install-mac.sh` builds both apps, installs FerretLink Console and
FerretLink Client in /Applications and signs them with a stable local
identity, so macOS keeps their Local Network, Screen Recording and
Accessibility permissions across rebuilds (ad-hoc signatures change every
build). Create the identity once: a self-signed certificate named
"FerretLink Local Signing" with the code-signing extended key usage, imported
into the login keychain with `security import … -T /usr/bin/codesign`. It's for
your own Mac only; other Macs need Developer ID signing and notarisation.

### macOS installer (client Macs)

```sh
scripts/build-mac-pkg.sh --url wss://HOST/agent/ws [--ca server-ca.pem] [--enrol KEY]
```

builds `FerretLink.pkg`: FerretLink Client in /Applications, and the
FerretLink service with its screen agent ("FerretLink Agent.app") in
/Library/Application Support/FerretLink. Installing it starts:

- `app.ferretlink.service` (LaunchDaemon, root): the server connection,
  enrolment, chat, commands, tools, files and shell sessions. Data in
  /Library/Application Support/FerretLink/Service (root only), log in
  /Library/Logs/FerretLink/service.log.
- `app.ferretlink.agent` (LaunchAgent in every GUI session, including the
  login window): screen capture and input for remote sessions.
- `app.ferretlink.client` (LaunchAgent at login): FerretLink Client.

The user allows "FerretLink Agent" under Screen Recording and Accessibility;
FerretLink Client opens and walks them through it. A Mac already enrolled by
FerretLink Client on its own keeps its device identity. A package built with
`--enrol` contains that key: revoke it if the package goes astray. Remove
with `sudo "/Library/Application Support/FerretLink/FerretLink Agent.app/Contents/MacOS/ferretlink-service" uninstall [--purge]`.

Signed with the local identity, the package only installs cleanly on the Mac
that built it (right-click > Open). Other Macs need `FERRETLINK_SIGN_ID`
("Developer ID Application"), `FERRETLINK_PKG_SIGN_ID` ("Developer ID
Installer") and notarisation.

## Windows, cross-compiled from macOS or Linux

Needs LLVM (`brew install llvm` on macOS, or your distribution's `llvm`,
`clang` and `lld` packages), `cargo install cargo-xwin --locked`, and the target
(`aarch64-pc-windows-msvc` for Windows on ARM, `x86_64-pc-windows-msvc` for
Intel/AMD). cargo-xwin downloads the Microsoft CRT and Windows SDK (Microsoft
licence terms apply).

```sh
export PATH="$(brew --prefix llvm)/bin:$PATH"   # macOS with Homebrew
cargo xwin build --release --target aarch64-pc-windows-msvc \
  -p ferretlink-endpoint -p ferretlink-viewer -p ferretlink-agent
```

Windows needs the WebView2 runtime (included with Windows 11).

## Development overrides

- `FERRETLINK_ALLOW_INSECURE=1` allows `ws://` to a non-loopback host. Test
  networks only.
- `FERRETLINK_SHOW_ON_START=1` opens the endpoint chat window at launch.
