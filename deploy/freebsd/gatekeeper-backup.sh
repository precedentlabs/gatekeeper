#!/bin/sh
# Backs up the server's databases, keys and config. Install in the jail as
# /usr/local/libexec/gatekeeper-backup.sh, 0755; runs as root, also while the server runs.
#
# The archive holds `master.key`, which decrypts the stored provider keys: keep every copy private.
# Exits 3 when a damaged tenant database was copied raw (old archives are kept); exits 1 on other failures (no archive).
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
mkdir -p "$work/$name/data"
copy_db() {
	copy=$work/$name/${1#"$DATA/"}
	mkdir -p "${copy%/*}" || return 1
	# A copy of the files alone could miss what is still in the write-ahead log, and `.backup` starts
	# over whenever the server writes.
	sqlite3 "$1" "VACUUM INTO '$copy'" || return $?
	check=$(sqlite3 "$copy" 'PRAGMA integrity_check') || return $?
	[ "$check" = ok ] || return 11
}
# The service's database first, and only then the list of the others: a tenant that is created
# meanwhile is then only an unused folder.
copy_db "$DATA/data/service.db" || {
	echo "cannot back up service database: $DATA/data/service.db" >&2
	exit 1
}
status=0
for db in "$DATA"/data/tenants/*/tenant.db; do
	[ -e "$db" ] || continue
	rc=0
	copy_db "$db" || rc=$?
	[ "$rc" -eq 0 ] && continue
	if [ ! -e "$db" ]; then
		rm -rf "${copy%/*}"
		continue
	fi
	case $rc in
	11 | 26) ;;
	*) exit 1 ;;
	esac
	rm -f "$copy"
	if ! cp -p "$db" "$copy"; then
		[ ! -e "$db" ] || exit 1
		rm -rf "${copy%/*}"
		continue
	fi
	if [ -e "$db-wal" ]; then
		cp -p "$db-wal" "$copy-wal" || [ ! -e "$db-wal" ] || exit 1
	fi
	tenant=${db#"$DATA/data/tenants/"}
	echo "damaged tenant database, copied raw: ${tenant%/tenant.db}" >&2
	status=3
done
cp -p "$DATA/data/host.key" "$DATA/data/master.key" "$work/$name/data/"
cp -p "$DATA/gatekeeper.toml" "$work/$name/"
tar -C "$work" -czf "$work/$name.tgz" "$name"
mv "$work/$name.tgz" "$BACKUPS/"
[ "$status" -ne 0 ] || find "$BACKUPS" -name 'gatekeeper-*.tgz' -mtime +$KEEP_DAYS -delete
exit "$status"
