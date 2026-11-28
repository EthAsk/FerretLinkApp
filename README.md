# FerretLink

By **Ethan Askew T/A Ferret Link**. Source-available under the Elastic License 2.0.

Self-hosted remote support and remote access for IT teams and MSPs. A small
Rust server on your own Ubuntu machine, a technician app for macOS and Windows
with a matching web console, and client apps and services for Windows, macOS
and Linux. Every feature is free; a paid licence adds code-signed apps, your
own branding and signed automatic updates.

> **Source-available, at your own risk.** Licensed under the
> [Elastic License 2.0](LICENSE): see [LICENSING.md](LICENSING.md) for a plain-
> English summary. Provided **as is, without warranty**. Only connect to
> computers you're authorised to manage. Read [DISCLAIMER.md](DISCLAIMER.md)
> before use.

## What's included

| Area | Included |
| --- | --- |
| Remote control | FerretLink sessions (end-to-end encrypted, H.264, several displays, clipboard, quality settings, reconnect), embedded RDP and VNC, all relayed through your server |
| Backstage | Windows: a private SYSTEM desktop the user never sees, with admin tools, a file browser and your toolbox. macOS and Linux: a private root shell |
| Toolbox | Upload scripts and programs once, run them on any device as System or as the signed-in user, with output and results kept |
| Files | Browse, download, upload, rename and delete on the device |
| Chat | Pop-up chat window on the device, with history |
| Consent | "Ask the user first" and a live-session banner, set per tenant and overridable per company, site and device; unattended access where you allow it |
| Organisation | Tenants, companies and sites, per-site enrolment keys with expiry and use limits |
| Technicians | Accounts with password and authenticator code (always on), passkeys in the web console, admin and technician roles, access limited to chosen tenants, companies or sites |
| Audit | Every sign-in, session, command, tool, file transfer and change, with who did it |
| Clients | Windows service and tray app (lock screen, sign-in screen, Ctrl+Alt+Del), macOS daemon and screen agent (including the login window), headless Linux service |
| Server | One binary with SQLite, behind Caddy; hardened systemd unit; encrypted backups; fail2ban and geofence examples for a public address |

## Requirements

- **Server:** Ubuntu 24.04 (or another systemd Linux), Caddy, and a name or
  address your technicians and devices can reach on port 443.
- **Technicians:** FerretLink Console on macOS or Windows, or the web console
  in any current browser.
- **Devices:** Windows 10 or 11, macOS 13 or later, or a systemd Linux server.

## Install

1. Build the server (`cargo build --release -p ferretlink-server`) and install
   it with the hardened unit and Caddy example in [deploy/](deploy/README.md).
2. Create the first admin: `ferretlink-server add-tech NAME --admin` prints a
   one-time setup code. Open `https://YOUR-SERVER/admin/`, choose **Set up your
   account** and add an authenticator.
3. Under **Organisation**, create a company and site and make an enrolment key.
4. Install the client on each device with that key: the silent Windows
   installer, the macOS package or the Linux service, all described in
   [deploy/README.md](deploy/README.md).

To put the server on the internet, follow "Putting it on the internet" in
[deploy/README.md](deploy/README.md): public certificates, fail2ban and a
geofence.

## Building

See [docs/BUILDING.md](docs/BUILDING.md) for the server, the desktop apps,
Windows cross-compiling and the macOS package. Apps you build yourself aren't
code-signed: Windows SmartScreen and macOS Gatekeeper will ask the user to
confirm them, and deploying through your RMM or MDM avoids most prompts.

## Layout

| Path | Purpose |
| --- | --- |
| `server/` | Relay, sign-in, organisation, toolbox, audit log, web console |
| `viewer/` | FerretLink Console, the technician app (Tauri); its pages also make the web console |
| `endpoint/` | FerretLink Client, the device tray app with chat and consent prompts (Tauri) |
| `service/` | Windows service, macOS daemon and Linux service |
| `core/` | The device side shared by the client app and the service |
| `screen/` | Screen capture, encoding and input |
| `native/` | The end-to-end encrypted session protocol |
| `remote/` | Embedded RDP (IronRDP) and VNC clients |
| `client/`, `proto/` | Shared connection code and protocol types |
| `agent/` | Headless agent and command-line test clients |
| `deploy/` | systemd units, Caddy, fail2ban, proxy, backups, Windows installer |
| `docs/` | Building and the security design |

## Security

How FerretLink protects devices and sessions is in
[docs/SECURITY.md](docs/SECURITY.md). Report vulnerabilities privately as
described in [SECURITY.md](SECURITY.md).

## Tests

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo audit && cargo deny check
python3 scripts/e2e-linux.py      # on Linux: server + Linux service end to end
```

## Licensing

Free to use with no limits under the [Elastic License 2.0](LICENSE), including
for supporting your clients. You may not offer FerretLink itself as a hosted
service. See [LICENSING.md](LICENSING.md), and
[ferretlink.com](https://ferretlink.com) for paid licences.

## Also by us

- [Quaver Desk](https://github.com/EthAsk/QuaverDesk): a self-hosted business
  phone system for small teams.
- [LLLanyard](https://github.com/EthAsk/LLLanyard): keeps API keys out of AI
  agents, in your system keychain.
