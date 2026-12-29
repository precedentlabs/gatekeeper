#!/bin/sh
# Builds GateKeeper in the build jail and installs it into the jail `gatekeeper`. Runs as root on the
# host; see README.md here.
#
#   deploy.sh REVISION UI_DIST.tgz
#
# REVISION is a tag or commit; UI_DIST.tgz is `ui/web/dist` built from it, made with
# `tar -C ui/web -czf UI_DIST.tgz dist`. The newest 5 releases and the
# one that ran before are kept.
set -eu

[ $# -eq 2 ] || { echo "usage: deploy.sh REVISION UI_DIST.tgz" >&2; exit 1; }
if [ "${DEPLOY_LOCKED:-}" != 1 ]; then
	DEPLOY_LOCKED=1 exec lockf -t 0 /var/run/deploy-gatekeeper.lock /bin/sh "$(realpath "$0")" "$@"
fi

REVISION=$1
UI_DIST=$2
KEEP=5
BUILD_JAIL=${BUILD_JAIL:-rustbuild}
BUILD_USER=${BUILD_USER:-builder}
JAILS=/usr/local/bastille/jails
JAIL=$JAILS/gatekeeper/root

# Without it, sh skips the clean-up when a signal ends it.
trap 'exit 1' HUP INT TERM
if ! jls -j "$BUILD_JAIL" >/dev/null 2>&1; then
	trap 'bastille stop "$BUILD_JAIL" >/dev/null || true' EXIT
	bastille start "$BUILD_JAIL" >/dev/null
fi

# Root never opens a file of the build jail by its path: code of a dependency runs there, and a link it
# left would lead to a file of the host. Only bytes cross the border.
in_build_jail() { jexec -U "$BUILD_USER" "$BUILD_JAIL" sh -c "$1"; }
in_build_jail '[ -d ~/gatekeeper-checkout ] || git clone -q https://github.com/precedentlabs/gatekeeper ~/gatekeeper-checkout'
in_build_jail "cd ~/gatekeeper-checkout && git fetch -q --tags origin && git checkout -q -f --detach '$REVISION^{commit}'"
in_build_jail 'cd ~/gatekeeper-checkout/ui/web && rm -rf dist && tar -xzf -' <"$UI_DIST"
in_build_jail 'cd ~/gatekeeper-checkout && PATH=$HOME/.cargo/bin:$PATH cargo build --release --locked -p gatekeeper'
release=$(date -u +%Y%m%dT%H%M%SZ)-$(in_build_jail 'git -C ~/gatekeeper-checkout rev-parse --short=12 HEAD')

folder=$JAIL/opt/gatekeeper/releases/$release
install -d -o root -g wheel -m 0755 "$folder"
in_build_jail 'cat ~/gatekeeper-checkout/target/release/gatekeeper' >"$folder/gatekeeper"
chmod 0755 "$folder/gatekeeper"
previous=$(readlink "$JAIL/opt/gatekeeper/current" || true)
if [ ! -e "$JAIL/var/db/gatekeeper/gatekeeper.toml" ]; then
	ln -sfh "releases/$release" "$JAIL/opt/gatekeeper/current"
	echo "installed $release; there is no server yet: run gatekeeper init (README.md)"
	exit 0
fi

jexec gatekeeper /usr/local/libexec/gatekeeper-backup.sh "before-$release"
ln -sfh "releases/$release" "$JAIL/opt/gatekeeper/current"
# Whether it runs shows below.
jexec gatekeeper service gatekeeper onerestart || true

# The server speaks first, so its greeting shows that it runs.
listen=$(sed -n 's/^listen *= *"\([^"]*\)".*/\1/p' "$JAIL/var/db/gatekeeper/gatekeeper.toml")
listen=${listen:-0.0.0.0:2222}
address=${listen%:*}
case $address in
0.0.0.0) address=127.0.0.1 ;;
'[::]') address=::1 ;;
'['*)
	address=${address#?}
	address=${address%?}
	;;
esac
i=0
until nc -w 2 "$address" "${listen##*:}" </dev/null 2>/dev/null | head -n 1 | grep -q '^SSH-2.0-GateKeeper'; do
	i=$((i + 1))
	if [ "$i" -ge 15 ]; then
		echo "no answer on $listen; see /var/log/gatekeeper/server.log. Previous release: ${previous:-none}" >&2
		exit 1
	fi
	sleep 1
done
echo "running: $release (previous: ${previous:-none})"

ls -1 "$JAIL/opt/gatekeeper/releases" | sort -r | tail -n +$((KEEP + 1)) | while read -r old; do
	[ "$old" = "${previous##*/}" ] || rm -rf "$JAIL/opt/gatekeeper/releases/$old"
done
