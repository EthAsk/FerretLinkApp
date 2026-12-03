# Deployment

Target: Ubuntu 24.04. `ferretlink-server` listens on 127.0.0.1:8443 only;
Caddy terminates TLS on 443 and forwards just the WebSocket, enrolment and
health paths.

- Binary: `/opt/ferretlink/bin/ferretlink-server` (root-owned, 0755)
- Data: `/var/lib/ferretlink` (owned by the `ferretlink` system user, 0700)
- Settings: `/etc/ferretlink/server.env` (root:ferretlink, 0640). Keys:
  `FERRETLINK_DB`, `FERRETLINK_BIND`, and `FERRETLINK_PUBLIC_URL`
  (e.g. `https://console.example.com`: the console's public address, which
  turns passkeys on there).
- Service: `ferretlink-server.service` (hardened systemd unit)
- TLS: `Caddyfile.example`. Clients trust the Caddy root via `FERRETLINK_CA_FILE`.

## Enrolling devices

In the app or web admin, open **Organisation**, create a company and site under the
tenant, then **Enrol devices** to create a key (shown once; set an expiry and
use count). On the computer, enter the key in FerretLink, or install with
`ferretlink-endpoint --enrol KEY` (or `FERRETLINK_ENROL=KEY`). The headless
agent takes `FERRETLINK_ENROL`. Credentials are saved to
`~/.ferretlink/credentials.json` (`FERRETLINK_CREDENTIALS_FILE` overrides).

## Technicians

Create the first admin on the server (prints a one-time setup code):

```sh
sudo -u ferretlink env FERRETLINK_DB=/var/lib/ferretlink/ferretlink.db \
  /opt/ferretlink/bin/ferretlink-server add-tech NAME --admin
```

Then, in FerretLink Console or at `https://SERVER/admin/`, choose **Set up
your account**, enter the code, choose a password and scan the QR code with
an authenticator app. Admins add everyone else under **Technicians**, with
access to the whole organisation or only chosen tenants, companies or sites
(**Access…**). An admin limited to one tenant can add technicians for that
tenant only. `add-tech` on the command line always gives the whole
organisation.
`reset-tech NAME` gives a locked-out technician a new setup code.

## Installing the server

### Debian or Ubuntu package

`scripts/build-deb.sh` (on Linux) makes `ferretlink-server_VERSION_ARCH.deb`.
`sudo apt install ./ferretlink-server_*.deb` installs the server, the
`ferretlink` user, `/etc/ferretlink/server.env` and a hardened systemd unit, and
starts it on `127.0.0.1:8443`. Put HTTPS in front (Caddy: see the examples in
`/usr/share/doc/ferretlink-server/`), set `FERRETLINK_PUBLIC_URL` in
`server.env`, restart, then open `https://YOUR-ADDRESS/admin/`.

### Docker

`deploy/docker/` has a Dockerfile and a `docker-compose.yml` with Caddy for
HTTPS: put your host name in `.env` (`FERRETLINK_HOST=support.example.com`) and
run `docker compose up -d`.

### First administrator

A new server has no accounts, so `/admin/` sends you to **Set up FerretLink**.
It asks for a setup token that only someone with access to the server can read:
it's in the server's log when it starts and in `first-run-token` next to the
database (`/var/lib/ferretlink/first-run-token` for the package). Enter it with
the username you want, then finish setting up the account (password and
authenticator) as described under Technicians. The page and token are gone once
there's an account. `add-tech` on the command line still works.

## Installers and the support page

Two folders hold what the server hands out (set in `server.env`):

- `FERRETLINK_DOWNLOAD_DIR` (default `/usr/share/ferretlink/downloads`):
  installers for technicians (the Windows package zip, the macOS installer, a
  Linux `.deb`). They're listed under Organisation, Enrol devices in the web
  console, for signed-in technicians only.
- `FERRETLINK_RUNNER_DIR` (default `/usr/share/ferretlink/runners`): the
  one-time support tool for each platform, as `windows-x86_64.zip`,
  `macos-aarch64.zip`, `linux-x86_64.zip` and so on. Make them with
  `scripts/build-runner.sh`.

## One-time support sessions

For someone who hasn't got FerretLink installed. In the Console choose
**+ One-time session**, pick the site and (optionally) who it's for, and give
them the code and `https://YOUR-ADDRESS/support`. They enter the code, download
a small zip, extract it and run the program inside. It connects as a temporary
device in that site, asks them before sharing their screen as usual, and when
the session ends (you choose End session, they choose End session, or it's been
offline three minutes) the device is deleted and the program removes itself.

- A code is 6 digits, works once and runs out after 30 minutes. Codes are
  stored as hashes. Wrong codes are limited per address and across the whole
  server.
- The zip holds the program and `ferretlink-run.json` (your server address and
  the code) side by side, so the user must extract the zip first.
- Unsigned programs make Windows and macOS warn; the support page says so.
  Signed builds come with a paid licence.
- Chat, screen sharing, commands and files follow the site's tenant settings,
  like any device.

## Licence, white label and updates (paid edition)

The free edition needs nothing. A paid licence is a signed text file from
Ferret Link, checked on the server with no call home: paste it under **Licence**
in the Console, or `ferretlink-server licence install FILE`.

- **White label**: name, accent colour, logo and support text, shown in the
  console, the client app and chat, and the support page.
- **Signed apps** (built with `FERRETLINK_SIGNED_BUILD=1`) only enrol with a
  server that has a valid licence, and check the licence themselves.
- **Signed auto-update**: servers with a valid licence let the Linux service
  update itself from the signed update list (`FERRETLINK_UPDATE_URL` overrides
  where it is); every download is checked against the signed list first.
- Licences are counted per technician (accounts that can sign in) or per
  concurrent session. Going over never blocks anyone: it's noted in the
  Licence page and the audit log.
- When a licence expires everything keeps working for 30 days. After that
  branding goes back to Ferret Link and signed apps stop enrolling new devices;
  existing devices carry on.

## Account and passkeys

**Account** in the footer changes your password (it needs the current one and
a fresh authenticator code, and signs your other sessions out). Passkeys are
added in the web console at the server's public https address
(`FERRETLINK_PUBLIC_URL`), not in the app or on an IP address.

## Windows endpoints, silently (RMM or Group Policy)

`scripts/build-windows-package.sh [x86_64|aarch64]` makes a zip with the
service, the tray app and `install.ps1`. Unpack it on the computer and run, as
Administrator or SYSTEM:

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1 -Url wss://HOST/agent/ws -Enrol KEY
```

Add `-Ca server-ca.pem` for a private certificate. Run it with no arguments to
upgrade, or with `-Uninstall` to remove. Programs you build yourself aren't
code-signed, so expect SmartScreen or antivirus warnings, and copy the zip
only from somewhere you trust (the build prints its SHA-256). Paid licences
include signed builds.

## Linux servers (headless)

For servers: a root shell, commands and tools (System only), file transfer and
tunnels. No desktop, so no screen sharing, chat window or consent prompt.

```sh
cargo build --release -p ferretlink-service      # on Linux
sudo ./ferretlink-service install --url wss://HOST/agent/ws --enrol KEY   # add --ca FILE for a private certificate
journalctl -u ferretlink-agent                   # log
sudo /usr/local/sbin/ferretlink-service uninstall [--purge]
```

It needs systemd and OpenSSL 3, and a C library at least as new as the machine
it was built on. In the Console, open the shell with the same button as
backstage.

## Backups

Everything the server keeps is in its database, including authenticator secrets
and tenant VNC passwords.

`ferretlink-server backup FILE` takes a consistent copy while the server runs.
`backup.sh` does that nightly, encrypts the copy with
[age](https://age-encryption.org) and optionally rsyncs it elsewhere:

1. On another machine: `age-keygen -o ferretlink-backup.key`. Keep that file
   off the server (a password manager or offline media).
2. On the server: `apt install age rsync`; install `backup.sh` to
   `/opt/ferretlink/bin/` (root, 0755) and the `ferretlink-backup.service` and
   `.timer` units to `/etc/systemd/system/`.
3. Create `/etc/ferretlink/backup.env` (root:ferretlink, 0640) with
   `FERRETLINK_BACKUP_RECIPIENT=age1…` and, for an off-box copy,
   `FERRETLINK_BACKUP_DEST=user@host:path/` (the `ferretlink` user needs an SSH
   key for it).
4. `systemctl enable --now ferretlink-backup.timer`, then
   `systemctl start ferretlink-backup.service` and check
   `journalctl -u ferretlink-backup`.

Test a restore before relying on it (steps are at the top of `backup.sh`). With
a private certificate (`tls internal`), also back up Caddy's CA: clients pin it.

## Health

`https://HOST/healthz` answers `ok` while the server is running. Point your
monitoring at it.

## Updating the server

Take a backup, install the new binary over `/opt/ferretlink/bin/ferretlink-server`,
`systemctl restart ferretlink-server`, check `/healthz`. Compare the allowed
paths in your Caddyfile with the example: new releases can add some. (The one-time
support page, first-run page, installers and licence/branding need
`/agent/redeem`, `/support*`, `/first-run*`, `/tech/download*`, `/tech/password`
and `/branding.json`.)

## Putting it on the internet

`Caddyfile.public.example` serves the server at a public name (for example
`support.example.com`) behind an SNI proxy (`proxy/README.md`), with Let's
Encrypt certificates. The Console and devices then need no CA file: the
server address is that name and devices use `wss://support.example.com/agent/ws`.
Set `FERRETLINK_PUBLIC_URL=https://support.example.com` to turn on passkeys.

Protection:

- Every technician signs in with a password and an authenticator code, or on
  the public address with a passkey; there's no way to turn this off. The
  server locks accounts and addresses after repeated failures.
- fail2ban (`fail2ban/`): 8 failed sign-ins, set-up codes, enrolment keys or
  device credentials in 10 minutes bans the address in Caddy for an hour, then
  longer each time, up to a week. Bans are enforced in Caddy, not the
  firewall, because connections arrive from the proxy. Install the four files
  (`action-…` to `/etc/fail2ban/action.d/caddy-ban.conf`, `filter-…` to
  `filter.d/ferretlink.conf`, `jail-…` to `jail.d/ferretlink.conf`,
  `ferretlink-ban-sync` to `/usr/local/sbin/`) and keep your own networks in
  `ignoreip`. `fail2ban-client status ferretlink` lists bans;
  `fail2ban-client set ferretlink unbanip ADDRESS` lifts one.
- Geofence on the proxy for countries you never work from (`proxy/`).
- FerretLink has not had an independent penetration test. Review
  [docs/SECURITY.md](../docs/SECURITY.md) and decide what you put on a public
  server accordingly.
