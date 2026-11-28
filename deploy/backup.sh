#!/bin/sh
# Nightly server backup: copy the database, encrypt it, send it off the box,
# and keep two weeks locally. Run by ferretlink-backup.service.
#
# Settings (/etc/ferretlink/backup.env):
#   FERRETLINK_BACKUP_RECIPIENT  age public key (age1...). Required: backups
#                                hold authenticator secrets and VNC passwords.
#                                Keep the private key OFF this server.
#   FERRETLINK_BACKUP_DEST       optional rsync destination for the off-box
#                                copy, e.g. backup@host:ferretlink/
#   FERRETLINK_BACKUP_KEEP_DAYS  local copies to keep (default 14)
#
# Restore: age -d -i key.txt ferretlink-DATE.db.age > ferretlink.db, stop the
# server, put it at FERRETLINK_DB (owner ferretlink, 0600), delete any
# ferretlink.db-wal / -shm beside it, start the server.
set -eu
umask 077

DB="${FERRETLINK_DB:-/var/lib/ferretlink/ferretlink.db}"
DIR="${FERRETLINK_BACKUP_DIR:-/var/lib/ferretlink/backups}"
BIN="${FERRETLINK_BIN:-/opt/ferretlink/bin/ferretlink-server}"
KEEP="${FERRETLINK_BACKUP_KEEP_DAYS:-14}"
: "${FERRETLINK_BACKUP_RECIPIENT:?set FERRETLINK_BACKUP_RECIPIENT to an age public key}"

mkdir -p "$DIR"
plain="$DIR/.working-$$.db"
out="$DIR/ferretlink-$(date -u +%Y%m%dT%H%M%SZ).db.age"
trap 'rm -f "$plain" "$out.part"' EXIT

FERRETLINK_DB="$DB" "$BIN" backup "$plain"
age -r "$FERRETLINK_BACKUP_RECIPIENT" -o "$out.part" "$plain"
mv "$out.part" "$out"
rm -f "$plain"

find "$DIR" -name 'ferretlink-*.db.age' -mtime "+$KEEP" -delete

if [ -n "${FERRETLINK_BACKUP_DEST:-}" ]; then
  rsync -a "$out" "$FERRETLINK_BACKUP_DEST"
fi
echo "backup written: $out"
