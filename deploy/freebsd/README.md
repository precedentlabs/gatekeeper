# GateKeeper on FreeBSD, in a Bastille jail

There is no FreeBSD file in the releases: these scripts build the server in one jail and run it in
another. The jail shares the host's addresses. Only the SSH port is open; the web UI is reached
through the tunnel, so it needs no web server, name or certificate. The client is not supported on
FreeBSD.

In the examples the server listens on `192.0.2.1:2022` and people reach it at `gate.example.com:2022`.

## Build jail (once)

A jail `rustbuild` with a user `builder` who has [rustup](https://rustup.rs) with the stable toolchain,
and with the packages `git` and `cmake`. Other names: set `BUILD_JAIL` and `BUILD_USER`. The web UI
needs Node.js and can be built on any computer.

## Jail (once)

```sh
bastille create gatekeeper 15.2-STABLE inherit
bastille pkg gatekeeper install -y sqlite3
J=/usr/local/bastille/jails/gatekeeper/root
jexec gatekeeper pw useradd gatekeeper -u 1200 -d /nonexistent -s /usr/sbin/nologin -c "GateKeeper"
jexec gatekeeper install -d -o root -g wheel -m 0755 /opt/gatekeeper/releases /usr/local/libexec \
    /usr/local/etc/newsyslog.conf.d
jexec gatekeeper install -d -o gatekeeper -g gatekeeper -m 0700 /var/db/gatekeeper
jexec gatekeeper install -d -o root -g wheel -m 0700 /var/db/gatekeeper-backups
install -m 0755 gatekeeper.rc $J/usr/local/etc/rc.d/gatekeeper
install -m 0755 gatekeeper-backup.sh $J/usr/local/libexec/gatekeeper-backup.sh
install -m 0644 newsyslog.conf $J/usr/local/etc/newsyslog.conf.d/gatekeeper.conf
echo '30 3 * * * root /usr/local/libexec/gatekeeper-backup.sh' > $J/etc/cron.d/gatekeeper-backup
install -m 0700 deploy.sh /root/deploy-gatekeeper.sh
```

## First start

```sh
/root/deploy-gatekeeper.sh v0.1.0 UI_DIST.tgz
jexec -U gatekeeper gatekeeper /opt/gatekeeper/current/gatekeeper init \
    --config /var/db/gatekeeper/gatekeeper.toml --public-address gate.example.com:2022 --admin alice
```

It prints two invites that are valid for 72 hours. Set `listen = "192.0.2.1:2022"` and your `timezone`
in `/var/db/gatekeeper/gatekeeper.toml`, then:

```sh
bastille sysrc gatekeeper gatekeeper_enable=YES
jexec gatekeeper service gatekeeper start
```

Open the port in `/etc/pf.conf`, check with `pfctl -nf /etc/pf.conf` and load with `pfctl -f /etc/pf.conf`:

```text
pass in on $ext_if proto tcp to 192.0.2.1 port 2022 flags S/SA keep state
```

## Update

`/root/deploy-gatekeeper.sh vX.Y.Z UI_DIST.tgz` backs up, installs, restarts and waits for the server's
greeting. To go back, stop the service, point `/opt/gatekeeper/current` to the earlier release and, if
the newer version changed the database, restore the backup `gatekeeper-before-…` first.

## Backups

Every night at 03:30, and before each update, to `/var/db/gatekeeper-backups` in the jail, for 14 days.
They hold the server's keys. Copy them to another machine: these are on the same disks. To restore, stop
the service, delete `data/gatekeeper.db-wal` and `data/gatekeeper.db-shm`, put the files of the archive
back (`gatekeeper.toml` in `/var/db/gatekeeper`, the rest in its folder `data`), owned by `gatekeeper`.
