# Security policy

## Reporting a vulnerability

Please report security problems **privately**, never in public issues,
discussions or pull requests.

- Email: **enquiries@ferretlink.com** (put "Security" in the subject)
- Or use GitHub's **Report a vulnerability** button on this repository
  (Security → Advisories).

Please include:

- what you found and why it matters (what an attacker could do);
- steps to reproduce it, or a proof of concept;
- the commit you tested (`git log -1 --oneline`);
- how you'd like to be credited, if at all.

### What happens next

| When | What we do |
| --- | --- |
| Within 3 UK business days | Confirm we've received your report. |
| Within 10 UK business days | Tell you whether we've reproduced it, and how serious we think it is. |
| Until it's fixed | Keep you updated at least every 2 weeks. |
| When it's fixed | Release the fix, publish an advisory, and credit you (if you want). |

We ask you to keep the details private until a fix is released, or for 90 days
from your report, whichever is sooner. If we need longer, we'll explain why and
agree a date with you.

We do not run a paid bug bounty.

### Safe harbour

We won't pursue or support legal action against good-faith research that
follows this policy. While testing, please:

- use your own installation and your own devices, or ones you have written
  permission to test;
- not access, change or delete other people's data, screens or files;
- not degrade a service for its users (no denial-of-service);
- stop and tell us straight away if you reach data that isn't yours.

### In scope

This repository: the server, the Console app and web console, the client apps
and services for Windows, macOS and Linux, the protocol and its encryption, and
the deployment examples in `deploy/`.

### Out of scope

- Upstream projects such as Tauri, IronRDP, Caddy or the operating systems
  (report those to them; tell us too if FerretLink's use of them makes it
  worse).
- Findings on installations whose operator hasn't followed the checklist below.
- Missing best-practice headers or settings with no demonstrated impact.
- Social engineering, and physical attacks.

## Supported versions

Only the latest version on the `main` branch receives security fixes.

## Operator checklist

You run your own installation, so its security is in your hands. At minimum:

- Keep the server on 127.0.0.1 behind Caddy, as in `deploy/`, so only the
  listed paths are reachable; compare your Caddyfile's allowed paths with the
  example after each update.
- Use a public certificate, or give every client the server's CA file.
- Install fail2ban as described in `deploy/README.md`, and consider a
  geofence for countries you never work from.
- Give technicians access only to the clients they work on, remove people who
  leave straight away, and review the audit log.
- Make enrolment keys short-lived with a use limit, and revoke any that go
  astray.
- Back up the database with `ferretlink-server backup`, encrypted, off the
  server, and test a restore.
- Keep the server and its packages updated (unattended upgrades) and install
  new FerretLink releases promptly.

## How FerretLink protects you

The full design, control by control, is in
[docs/SECURITY.md](docs/SECURITY.md). In short:

- Every technician signs in with a password and an authenticator code, or a
  passkey; MFA can't be turned off. Sign-ins are rate-limited and locked out
  after repeated failures.
- Devices enrol with single-site, expiring keys and get their own credentials;
  only hashes are stored.
- FerretLink sessions are end-to-end encrypted between the Console and the
  device; the server relays data it can't read or alter.
- Technicians can be limited to chosen tenants, companies or sites, and the
  server enforces it on everything it sends and accepts.
- Every sign-in, session, command, tool, file transfer and change is in the
  audit log with who did it.
- The server runs as a hardened systemd service; dependencies are checked by
  `cargo audit` and `cargo deny` on every change and weekly.
