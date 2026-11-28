# Security design

How FerretLink protects devices, technicians and sessions. To report a
vulnerability, see [SECURITY.md](../SECURITY.md).

## Controls

- Server binds to localhost only; Caddy terminates TLS and forwards only the
  agent and technician WebSocket, tunnel and enrolment paths and `/healthz`
  (everything else 404).
- Clients refuse plain `ws://` to remote hosts and can pin the server's CA
  (`FERRETLINK_CA_FILE`).
- Per-device credentials from enrolment: the server picks the device ID and a
  256-bit secret, stores only its SHA-256 hash, and checks it in constant
  time on every connection and tunnel. Removing a device deletes its
  credentials, drops its live connection, and tells it to forget them.
- Enrolment keys belong to one site, expire (1 hour to 30 days), have a use
  limit or are unlimited until expiry, can be revoked, and are stored only as
  hashes. They're shown once. A key can only create a new device, never
  take over an existing one. Failed attempts are delayed and audited.
- Organisation tree (tenant > company > site > device): each tenant has its
  own VNC password and screen-sharing policy; changes are audited.
- Technician accounts: each technician has their own username, password
  (Argon2id, at least 12 characters) and authenticator code (TOTP, RFC 6238;
  each code works once, one step of clock drift allowed). There are no
  shared logins or tokens. The first admin is created on the server
  (`ferretlink-server add-tech NAME --admin`), which prints a one-time setup
  code (48 hours); admins add others in the app. Setup codes, session tokens
  and enrolment keys are stored only as SHA-256 hashes.
- Passkeys (WebAuthn, web console only): a technician can add passkeys under
  Passkeys and then sign in with one instead of password + code. The
  authenticator must verify the person (fingerprint, face or PIN), so a
  passkey counts as both factors, and it's bound to the console's domain, so
  it can't be phished. Adding one needs a fresh authenticator code (a stolen
  browser session can't add its own). On only when `FERRETLINK_PUBLIC_URL`
  is an https domain; every passkey request must come from that origin.
  Disabled or locked accounts can't use them; resetting a technician removes
  their passkeys; failures count toward the address throttle and fail2ban;
  adds, removals, uses and failures are audited.
- Sign-in limits: five wrong tries lock the account for 1 minute, doubling
  to 30; 20 failures from one address in 15 minutes block that address.
  Unknown usernames take as long as wrong passwords. Every sign-in, failure,
  sign-out and account change is audited with the technician's name, and
  every technician action in the audit log names who did it.
- Sessions: the app gets a bearer token (14 days) kept in the system
  keychain; the web admin gets an HttpOnly, Secure, SameSite=Strict cookie
  (12 hours). Cookie requests must carry this server's own Origin (checked on
  sign-in and on every WebSocket). Open connections re-check the session
  every 20 seconds, so disabling, resetting or deleting a technician (or
  signing out) cuts them off.
- Web admin (`/admin/`): the same pages as the app, served from the server
  binary with a strict CSP (no inline or remote scripts, no framing). It
  never receives tenant VNC passwords and can't open tunnels: remote control
  is handed to the app with a `ferretlink://connect` link, which the app
  asks the technician to confirm before connecting.
- Only admins can add, reset, disable or delete technicians, and nobody can
  do that to their own account.
- Access limits: a technician (admin or not) can be limited to chosen
  tenants, companies or sites. The server filters everything it sends them
  (devices, organisation, enrolment keys, toolbox, chat, runs, audit) and
  refuses anything outside it: tunnels and file transfer, commands, tools,
  chat, organisation changes and policy. Creating or deleting tenants and
  changing the toolbox need access to the whole organisation. A limited
  admin sees and manages only technicians entirely inside their own access,
  can only hand out access inside it, and can't change their own. If
  everything someone was limited to is deleted, they see nothing, never
  everything. Changes to someone's access end their open connections.
- Toolbox items can be limited to some clients; the server refuses to run
  them on any other device.
- Input limits: 64 KiB frames, 4 KiB chat text, validated device IDs.
- Hardened systemd unit (dedicated user, read-only filesystem except its data
  dir, no capabilities, syscall filter).
- `cargo audit` and `cargo deny` run in CI (and weekly); dependencies pinned
  with `Cargo.lock`. One accepted advisory: RUSTSEC-2023-0071 (`rsa`, used by
  the RDP sign-in library; no RSA private key is used here).
  Known warnings, all transitive through Tauri: `chrono` and `proc-macro-error`
  unmaintained (RUSTSEC-2026-0543, RUSTSEC-2024-0370), `glib` iterator
  unsoundness on Linux (RUSTSEC-2024-0429). Re-check on each Tauri upgrade.
- Apps never use innerHTML for chat; a strict CSP blocks inline and remote scripts.
- The app keeps only its session token (keychain), the server address and the
  certificate path (settings file); never passwords or codes.

- RDP/VNC tunnels: outbound-only on both sides; the agent connects only to
  127.0.0.1 on allowed ports (default 3389, 5900; `FERRETLINK_TUNNEL_PORTS`);
  tunnel IDs are random, single-use and bound to the device; every open,
  close (with byte counts) and failure is written to the `audit` table; the
  end user is told when a session starts and ends. The viewer's local
  listener binds 127.0.0.1 only, accepts one connection and then closes.

- Clipboard (FerretLink sessions): text only, 256 KiB at most, inside the
  end-to-end encrypted channel, and only when the technician picks "send" or
  "copy" (nothing syncs on its own). The Console ignores clipboard contents
  from a device unless it just asked for them.
- Automatic reconnect is off unless the technician turns it on for that
  window. Every attempt is an ordinary session request (consent, audit), and
  it stops if the user declines, doesn't answer or presses Stop.

- Embedded RDP (IronRDP): TLS + CredSSP/NLA end to end between technician and
  endpoint; the server relays ciphertext only. RDP certificates aren't
  pinned (they're normally self-signed); CredSSP binds the server key to the
  NTLM exchange. Credentials are typed per session and never stored.

- Screen sharing (VNC): the endpoint serves its own screen (the `screen`
  crate) into the tunnel only. It never listens on a network port and isn't
  a general VNC server. Each session needs the tenant's VNC password, which
  is generated per tenant, stored on the server and held by the viewer in
  memory only (never shown in the UI).
- Tenant policy, changed by technicians and audited:
  - "Ask the user first" (default on): the endpoint asks the user to Allow
    or Don't allow; no answer within 60 s counts as a refusal. Off means
    unattended access. With the Windows service, a locked computer or one
    at the sign-in screen isn't asked (nobody could answer); the device
    reports this and it's audited. Backstage never asks and is private:
    it runs on a hidden desktop, never shows or controls the user's screen,
    and shows the user no banner, card or chat note (for confidential work
    such as reports a director asked for). It's audited on the server and
    still needs the tenant's VNC password.
  - "Session live banner" (default on): an always-on-top bar with a Stop
    button for as long as a share is active.
  - Every request is audited with whether the user was asked.
- The service starts the tray app (`ferretlink-endpoint.exe`) as the
  signed-in user, in their own session and with their own token (never
  SYSTEM), when they sign in or when a request or chat arrives and no tray
  app is connected (at most every 30 seconds).
- Windows service: runs as SYSTEM; config and credentials live in
  `C:\ProgramData\FerretLink`, readable only by SYSTEM and Administrators.
  The tray app talks to it over a local pipe that accepts only the console
  session. Screen helpers are started per session over a random pipe that
  only SYSTEM can open. Ctrl+Alt+Del goes through `SendSAS`.
- Backstage: a separate desktop in session 0 that the user never sees. It
  never asks the user and shows them nothing. A launcher bar on that desktop
  starts the usual admin tools (Command Prompt, PowerShell, Task Manager,
  Registry, the MMC consoles, System Info, Notepad) and a file browser as
  SYSTEM, and lists the open windows. Everything started there is in a job
  object that ends with the session. The bar also offers the tenant's
  toolbox (only if the tenant allows tools): a click sends the tool's id over
  a second SYSTEM-only pipe to the service, which asks the server; the
  server runs it only while that backstage session is open, as the
  technician who opened it, through the normal checked, audited run. It
  runs on the backstage desktop until its window is closed or backstage ends.
- macOS service: a launchd daemon running as root; config, credentials and
  the device's identity key live in /Library/Application Support/FerretLink/Service
  (root only, 0700). Two local sockets in /var/run/ferretlink: `ui.sock`
  accepts only the user who owns the console (never root), for FerretLink
  Client; `agent.sock` accepts only the installed FerretLink Agent binary
  (checked by the peer's executable path), and the daemon only uses an agent
  running as the console user (root at the login window). Each screen session
  gets a new agent connection matched by a random one-time token.
- macOS shell (backstage): a root login shell on a private pseudo-terminal,
  opened over the same end-to-end encrypted channel as FerretLink sessions.
  It never asks or shows the user anything and is audited like backstage;
  its process group is killed when the session ends. "User session" runs use
  `launchctl asuser` and `sudo -u` as the console user.

- Linux service (headless): runs as root under systemd; settings in
  /etc/ferretlink-agent and credentials and identity key in
  /var/lib/ferretlink-agent (root only). The enrolment key is dropped from the
  settings once used. It offers the same private, end-to-end encrypted root
  shell as the macOS one, which never asks anyone (there's no desktop to ask
  on), so access to a Linux device is root access: limit technicians
  accordingly. "User Context" runs are refused rather than run as root.

- Backups: `ferretlink-server backup` writes an owner-only copy of the
  database (authenticator secrets and VNC passwords included); the nightly
  script encrypts it with age to a key kept off the server before it's kept or
  copied anywhere.

- Toolbox and commands: files are uploaded by technicians (64 MB limit),
  stored with their SHA-256, and fetched by a device only for a specific run,
  once, within ten minutes, with the device's credentials. The device checks
  the hash before running. Runs go to a private folder next to the
  credentials and are deleted afterwards; output is capped at 32 KiB and runs
  are stopped after 15 minutes. Every upload, removal, run and result is
  audited and kept in the `run` table. The tenant setting "Allow commands, tools
  and files" (default on) turns it off. Each run picks a session:
  - System session (default): silent, no window and no message to the user;
    SYSTEM with the Windows service.
  - User session: the service starts it as the signed-in user (their token,
    environment and desktop, never SYSTEM), so its windows appear for them,
    and the chat tells them. The run folder is opened to that user read and
    execute only; output comes back over an anonymous pipe (not a file they
    could swap), and everything it starts is in a job object, killed on
    timeout or when the run ends.

- File transfer: the app's Files tab opens a tunnel to the device on a
  marker port; the device serves its files over it with the agent's rights
  (SYSTEM with the Windows service), silently. It follows the same tenant
  setting (now "Allow commands, tools and files"). The web admin never opens
  tunnels, so it hands over to the app. Paths must be absolute; new names
  can't contain separators; uploads are written beside the target and
  swapped in only when complete; deletes take files and empty folders only.
  Opening a session is audited with the technician's name, and the device
  audits every download, upload, new folder, delete and rename (listing
  isn't logged). Downloads go to the technician's Downloads folder.

- VNC encrypts neither the screen nor the input itself; both are protected by
  TLS between each side and the server, so the relay could read them. The
  VNC password is DES-based and limited to 8 characters, so it's a second
  factor behind the tunnel's token check, not the main control.

- Native remote access (the app's Native button, and backstage) is end-to-end
  encrypted between the app and the device; the server relays sealed
  messages it can't read or alter. Each device makes an Ed25519 identity key
  on first start (next to its credentials, so SYSTEM/admins only with the
  service) and reports the public half; the server keeps the first one it
  sees and audits, without accepting, any different key later. A session
  starts with an X25519 exchange; the device signs the transcript with its
  identity key; keys come from HKDF-SHA256 and messages are
  ChaCha20-Poly1305 with counter nonces, so tampering, replay and reordering
  all end the session. The app pins each device's key the first time
  (checking it matches the server's record) and refuses a different one
  after that until a technician resets it in Manage. Video is H.264 from
  Windows' own encoder; input is pointer and keys like VNC.
  Limit: the device doesn't authenticate the technician's end
  cryptographically. It relies on the server's tunnel checks (and the
  user's consent for screen sessions), so a compromised server could open
  its own session; what E2E stops is reading or tampering with sessions
  technicians open.
  Several displays: the technician picks which one to see, and can open
  more windows (one per display); a further window from the same
  technician onto a session the user is already sharing with them doesn't
  ask again (audited). Terminal servers: the technician can pick another
  signed-in Windows session. The user in it can't be asked yet (only the
  console's tray app is), so that's allowed only when they're disconnected
  or the tenant doesn't ask first, and it's audited with the session number.
