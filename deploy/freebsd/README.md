# GateKeeper on FreeBSD, in a Bastille jail

There is no FreeBSD file in the releases: these scripts build the server in one jail and run it in
another. The jail shares the host's addresses. Only the SSH port is open; the web UI is reached
through the tunnel, so it needs no web server, name or certificate. The client is not supported on
FreeBSD.

In the examples the server listens on `192.0.2.1:2022` and people reach it at `gate.example.com:2022`.

## Build jail (once)

A jail `rustbuild` with a user `builder` who has [rustup](https://rustup.rs) with the stable toolchain,
and with the packages `git` and `cmake`. Other names: set `BUILD_JAIL` and `BUILD_USER`. The web UI
needs Node.js and can be built on any computer, in a checkout of the revision you install:

```sh
npm ci --ignore-scripts --prefix ui && npm run build --prefix ui
tar -C ui/web -czf UI_DIST.tgz dist
```

## Jail (once)

As root on the host, in this folder. Take the FreeBSD release of the host.

```sh
bastille bootstrap 15.2-STABLE
bastille create gatekeeper 15.2-STABLE inherit
bastille config gatekeeper set allow.mlock 1
bastille restart gatekeeper
bastille pkg gatekeeper install -y sqlite3
J=/usr/local/bastille/jails/gatekeeper/root
jexec gatekeeper pw useradd gatekeeper -u 1200 -L daemon -d /nonexistent -s /usr/sbin/nologin -c "GateKeeper"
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

`allow.mlock` and the login class `daemon`, which may lock 128 MB, let the server keep its keys out of
the swap. The class also decides how many files the server may open: five for each organization and one
for each connection. By default that is the most the system allows (`sysctl kern.maxfilesperproc`).

## First start

```sh
/root/deploy-gatekeeper.sh vX.Y.Z UI_DIST.tgz
jexec -U gatekeeper gatekeeper /opt/gatekeeper/current/gatekeeper init \
    --config /var/db/gatekeeper/gatekeeper.toml --public-address gate.example.com:2022 \
    --organization "Example Ltd" --admin alice
```

It prints an invite for `alice`, the first service admin, that is valid for 72 hours. Set
`listen = "192.0.2.1:2022"` and your `timezone` in `/var/db/gatekeeper/gatekeeper.toml`, then:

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
greeting. It does not renew itself, the rc script or the backup script: install those again when they
changed.

The data of 0.2.0 and older cannot be taken over. Stop the service, move `/var/db/gatekeeper` away,
create the folder again as above, install the new backup script and go on with "First start".

To go back to a release in `/opt/gatekeeper/releases`:

```sh
jexec gatekeeper service gatekeeper stop
jexec gatekeeper ln -sfh releases/OLD /opt/gatekeeper/current
jexec gatekeeper service gatekeeper start
```

If the log then says that the database was written by a newer version of GateKeeper (or, in 0.3.0
and 0.3.5, "this database is from another version of GateKeeper"), restore the backup
`gatekeeper-before-…` of that update as below. Everything since the update is lost with that.

## Backups

Every night at 03:30, and before each update, to `/var/db/gatekeeper-backups` in the jail, for 14 days.
They hold the database of the service and of every organization, the config and the server's keys, but
not the audit export `data/audit.jsonl`. Copy them to another machine: these are on the same disks.

If a tenant database is damaged, the backup copies its `tenant.db` (and `-wal` if present) as is into
the archive, names the tenant on stderr, writes the archive, keeps older archives, and exits with
status 3; `deploy.sh` warns and continues on status 3, and stops on any other failure (such as a
disk-full error or a damaged `service.db`, which writes no archive and exits 1).

To restore one, as root in the jail:

```sh
service gatekeeper stop
mv /var/db/gatekeeper/data /var/db/gatekeeper/data.old
tar -C /var/db/gatekeeper --strip-components 1 -xzf /var/db/gatekeeper-backups/gatekeeper-NAME.tgz
chown -R gatekeeper:gatekeeper /var/db/gatekeeper
service gatekeeper start
```
