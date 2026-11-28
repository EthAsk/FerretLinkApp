# Disclaimer and operator responsibilities

**Please read this in full before installing or using FerretLink.**

In this document, "we", "us" and "the licensor" mean Ethan Askew T/A Ferret
Link. "You" and "the operator" mean the person or organisation that installs,
configures or runs the software, and anyone acting for them, including your
technicians.

By installing, running or using the software you accept this disclaimer, in
addition to the [LICENSE](LICENSE).

---

## 1. No warranty — provided "as is"

The software is provided **"as is" and "as available", without warranty of any
kind**, express or implied, including any implied warranty of satisfactory
quality, fitness for a particular purpose, accuracy, availability or
non-infringement. We do not promise the software will be uninterrupted,
error-free or secure, or that sessions, commands, file transfers, chat or
audit records will work, complete or be kept.

## 2. Limitation of liability

To the fullest extent permitted by law, we will not be liable to you or anyone
else for any loss or damage arising from or connected with the software or its
use, whether in contract, tort (including negligence), breach of statutory duty
or otherwise. This includes, without limitation: loss of profit, revenue,
business, contracts, goodwill or data; damage to or loss of data on computers
you connect to; downtime; security incidents; regulatory fines or penalties;
and any indirect or consequential loss.

**Nothing in this disclaimer limits or excludes liability for death or personal
injury caused by negligence, for fraud or fraudulent misrepresentation, or for
anything else that cannot lawfully be limited or excluded.**

If you have bought a paid licence, our total liability is further limited as set
out in [COMMERCIAL-TERMS.md](COMMERCIAL-TERMS.md).

## 3. Lawful use and authorisation

FerretLink gives the people you make technicians powerful access to other
computers: their screens, files, a SYSTEM or root shell, and the ability to
run programs. **You may only install it on, and connect to, computers you own
or are authorised to manage**, for example under a written agreement with your
client. Accessing a computer without authorisation can be a criminal offence
(in the UK, under the Computer Misuse Act 1990).

You are responsible for deciding who is a technician, what each one can reach
(the software's access limits help, but you set them), and for the actions of
your technicians.

## 4. Consent, privacy and monitoring

Viewing someone's screen, reading their files or chat, and using features that
don't ask or show the user anything (unattended access, backstage, the shell
and silent commands) involve personal data and may amount to monitoring. If
you use them, **you** are responsible for complying with the law that applies
to you, which in the UK includes UK GDPR, the Data Protection Act 2018 and the
rules on monitoring workers and communications. In particular you must, where
required:

- have a lawful basis and, for your clients, a written agreement covering
  remote access;
- tell the organisation and, where required, its staff how and when remote
  access is used, including access that doesn't prompt the user;
- choose the "Ask the user first" and banner settings appropriately for each
  client; and
- keep the audit log and other records for sensible periods and respond to
  data-subject requests.

On your own installation, the data stays on your server. We do not receive or
process it and we are not your data processor.

## 5. Security and hosting

You are responsible for securely hosting, configuring, updating, backing up and
monitoring your installation, including the server, database, network, TLS
certificates, enrolment keys, technician accounts and backups. A compromised
server or technician account can give an attacker access to every device
enrolled on it. Apply security updates promptly, keep technician accounts to
the people who need them, and restrict them to the clients they work on.

FerretLink has not had an independent penetration test. We recommend your own
review before you rely on it in production. Report vulnerabilities as
described in [SECURITY.md](SECURITY.md).

## 6. Commands, tools and files

Commands, tools and file changes run with high privileges (SYSTEM on Windows,
root on macOS and Linux) and can damage or erase data. You are responsible for
what your technicians run and upload, for keeping backups of the computers you
support, and for checking the tools in your toolbox.

## 7. Third-party software

The software works with or includes third-party components, such as Windows'
and macOS's own remote-desktop and screen features, Caddy, nginx and fail2ban.
We are **not affiliated with, endorsed by or responsible for** any of them.
Product names are trademarks of their respective owners.

## 8. Your indemnity

To the extent permitted by law, you agree to indemnify us against claims,
losses, fines and costs (including reasonable legal fees) brought by third
parties — including your clients, their staff, and regulators — that arise
from your installation, configuration or use of the software, your breach of
the licence or this disclaimer, or your breach of any law.

## 9. Not legal advice

Nothing in the software or its documentation is legal, regulatory or compliance
advice. Take your own professional advice about your obligations.

## 10. General

If any part of this disclaimer is found unenforceable, the rest continues to
apply. This disclaimer is governed by the law of England and Wales, and the
courts of England and Wales have exclusive jurisdiction, except where the law
of your country gives you a right to bring proceedings elsewhere.

*Version 2026-11-28.*
