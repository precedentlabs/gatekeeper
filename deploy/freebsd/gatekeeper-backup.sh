#!/bin/sh
# Backs up the server's database, keys and config. Install in the jail as
# /usr/local/libexec/gatekeeper-backup.sh, 0755; runs as root, also while the server runs.
#
# The archive holds `master.key`, which decrypts the stored provider keys: keep every copy private.
set -eu
umask 077

DATA=/var/db/gatekeeper
BACKUPS=/var/db/gatekeeper-backups
KEEP_DAYS=14

name=gatekeeper-${1:-$(date -u +%Y%m%dT%H%M%SZ)}
work=$(mktemp -d "$BACKUPS/.work.XXXXXX")
trap 'rm -rf "$work"' EXIT
# Without it, sh skips the clean-up when a signal ends it.
trap 'exit 1' HUP INT TERM
mkdir "$work/$name"
# A copy of the files alone could miss what is still in the write-ahead log, and `.backup` starts over
# whenever the server writes.
sqlite3 "$DATA/data/gatekeeper.db" "VACUUM INTO '$work/$name/gatekeeper.db'"
[ "$(sqlite3 "$work/$name/gatekeeper.db" 'PRAGMA integrity_check')" = ok ]
cp -p "$DATA/data/host.key" "$DATA/data/master.key" "$DATA/gatekeeper.toml" "$work/$name/"
tar -C "$work" -czf "$work/$name.tgz" "$name"
mv "$work/$name.tgz" "$BACKUPS/"
find "$BACKUPS" -name 'gatekeeper-*.tgz' -mtime +$KEEP_DAYS -delete
