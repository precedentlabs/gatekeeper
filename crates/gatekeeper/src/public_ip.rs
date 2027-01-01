//! Which addresses are public, for connections that must not reach an internal one.
//!
//! A client needs both [`PublicOnly`], which sees the names, and [`check_url`], which sees the
//! literal addresses: those never reach a resolver.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use reqwest::{
    Url,
    dns::{Addrs, Name, Resolve, Resolving},
};
use tokio::{sync::Semaphore, task::spawn_blocking};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Looking up a name blocks a thread of the pool that databases and logins need too.
static LOOKUPS: Semaphore = Semaphore::const_new(64);

/// Whether `ip` is an address of the public internet.
pub const fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

/// Refuses a URL whose host is a literal address that is not public. A name passes: [`PublicOnly`]
/// decides on its addresses.
pub fn check_url(url: &Url) -> Result<(), NotPublic> {
    // Read as the connector reads it. `Url` has already turned every way of writing an IPv4
    // address into the dotted one; only the brackets of an IPv6 address are left to remove.
    let literal = url.host_str().and_then(|host| {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        host.parse().ok()
    });
    if literal.is_some_and(|ip| !is_public(ip)) {
        return Err(NotPublic);
    }
    Ok(())
}

/// Resolves a name to its public addresses only, so that no connection is opened to another one.
/// A literal address in a URL never gets here: see [`check_url`].
pub struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = with_permit(&LOOKUPS, move || {
                // Port 0: the connector sets the one of the URL.
                #[expect(
                    clippy::disallowed_methods,
                    reason = "on the blocking pool, which must hold the permit"
                )]
                (name.as_str(), 0).to_socket_addrs()
            })
            .await??;
            Ok(public_only(addresses)?)
        })
    }
}

/// Runs `work` on the blocking pool with a permit that it holds to its end, also if nobody waits.
async fn with_permit<T: Send + 'static>(
    permits: &'static Semaphore,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BoxError> {
    let permit = permits.acquire().await?;
    Ok(spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await?)
}

/// There is no public address to connect to.
#[derive(Debug, thiserror::Error)]
#[error("not a public address")]
pub struct NotPublic;

/// The public ones of the addresses a name resolved to.
fn public_only(
    addresses: impl Iterator<Item = SocketAddr> + Send + 'static,
) -> Result<Addrs, NotPublic> {
    let mut public = addresses
        .filter(|address| is_public(address.ip()))
        .peekable();
    if public.peek().is_none() {
        return Err(NotPublic);
    }
    Ok(Box::new(public))
}

const fn is_public_v4(ip: Ipv4Addr) -> bool {
    !matches!(
        ip.octets(),
        [0 | 10 | 127 | 224.., ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            // Azure's host service: looks public, answers only inside a virtual machine.
            | [168, 63, 129, 16]
    )
}

const fn is_public_v6(ip: Ipv6Addr) -> bool {
    match ip.segments() {
        // IPv4-mapped and the NAT64 prefix 64:ff9b::/96: the IPv4 address inside decides.
        [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => {
            let [.., a, b, c, d] = ip.octets();
            is_public_v4(Ipv4Addr::new(a, b, c, d))
        }
        // 2001::/23, 2001:db8::/32, 2002::/16 (6to4) and 3fff::/20.
        [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..] => false,
        // Of the rest only global unicast, 2000::/3.
        [first, ..] => first & 0xe000 == 0x2000,
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, time::Duration};

    use futures_util::FutureExt as _;
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    fn ip(address: &str) -> IpAddr {
        address.parse().expect("an address")
    }

    /// The address `step` away from `ip`, where there is one.
    fn beside(ip: IpAddr, step: i8) -> Option<IpAddr> {
        Some(match ip {
            IpAddr::V4(ip) => {
                Ipv4Addr::from_bits(ip.to_bits().checked_add_signed(step.into())?).into()
            }
            IpAddr::V6(ip) => {
                Ipv6Addr::from_bits(ip.to_bits().checked_add_signed(step.into())?).into()
            }
        })
    }

    #[test]
    fn every_refused_range_ends_where_it_says() {
        // First and last address of each range. The addresses beside them are public.
        for (first, last) in [
            ("0.0.0.0", "0.255.255.255"),
            ("10.0.0.0", "10.255.255.255"),
            ("100.64.0.0", "100.127.255.255"),
            ("127.0.0.0", "127.255.255.255"),
            ("169.254.0.0", "169.254.255.255"),
            ("172.16.0.0", "172.31.255.255"),
            ("192.0.0.0", "192.0.0.255"),
            ("192.0.2.0", "192.0.2.255"),
            ("192.88.99.0", "192.88.99.255"),
            ("192.168.0.0", "192.168.255.255"),
            ("198.18.0.0", "198.19.255.255"),
            ("198.51.100.0", "198.51.100.255"),
            ("203.0.113.0", "203.0.113.255"),
            ("224.0.0.0", "255.255.255.255"),
            ("168.63.129.16", "168.63.129.16"),
            // Below and above 2000::/3.
            ("::", "1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("4000::", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2001::", "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2001:db8::", "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("2002::", "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            ("3fff::", "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff"),
        ] {
            let (first, last) = (ip(first), ip(last));
            assert!(!is_public(first), "{first}");
            assert!(!is_public(last), "{last}");
            for outside in [beside(first, -1), beside(last, 1)].into_iter().flatten() {
                assert!(is_public(outside), "{outside}");
            }
        }
    }

    #[test]
    fn an_ipv4_address_inside_ipv6_counts_as_itself_only_in_mapped_and_nat64_form() {
        for (address, expected) in [
            ("::ffff:8.8.8.8", true),
            ("::ffff:127.0.0.1", false),
            ("::ffff:10.0.0.1", false),
            ("::ffff:168.63.129.16", false),
            ("64:ff9b::8.8.8.8", true),
            ("64:ff9b::127.0.0.1", false),
            ("64:ff9b::192.168.0.1", false),
            // Outside the /96, and the local-use prefix 64:ff9b:1::/48.
            ("64:ff9b::1:808:808", false),
            ("64:ff9b:1::808:808", false),
            ("64:ff9b:1:ffff:ffff:ffff:808:808", false),
            // Neither mapped nor NAT64: IPv4-compatible, translated and 6to4.
            ("::8.8.8.8", false),
            ("::ffff:0:8.8.8.8", false),
            ("2002:808:808::1", false),
            ("2002:7f00:1::1", false),
        ] {
            assert_eq!(is_public(ip(address)), expected, "{address}");
        }
    }

    #[test]
    fn a_url_is_refused_for_a_literal_address_that_is_not_public() {
        for (url, refused) in [
            ("http://127.0.0.1", true),
            ("http://[::1]", true),
            ("http://[::ffff:7f00:1]", true),
            // Other ways of writing 127.0.0.1: hexadecimal, decimal, octal, shortened.
            ("http://0x7f.1", true),
            ("http://2130706433", true),
            ("http://017700000001", true),
            ("http://127.1.", true),
            ("https://key@10.0.0.1:8443/v1", true),
            ("https://8.8.8.8/v1", false),
            ("https://[2606:4700::1111]:8443/v1", false),
            // Names are the resolver's work, also one that resolves to 127.0.0.1.
            ("http://localhost:8080/v1", false),
            ("https://api.example.com/v1", false),
        ] {
            let parsed = Url::parse(url).expect("a URL");
            assert_eq!(check_url(&parsed).is_err(), refused, "{url}");
        }
    }

    #[tokio::test]
    async fn a_name_of_an_internal_address_opens_no_connection() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .dns_resolver(PublicOnly)
            .build()
            .expect("a client");

        let url = format!("http://localhost:{}/", address.port());
        let error = client.get(url).send().await.expect_err("refused");

        let mut chain = anyhow::Chain::new(&error);
        assert!(chain.any(<dyn Error>::is::<NotPublic>), "{error:?}");
        // Connections are accepted in the order they were made: ours is the first.
        let own = TcpStream::connect(address).await.expect("connects");
        let (_, peer) = listener.accept().await.expect("accepts");
        assert_eq!(peer, own.local_addr().expect("bound"));
    }

    #[tokio::test]
    async fn a_dropped_lookup_holds_its_permit_until_the_blocking_call_ends() {
        static PERMITS: Semaphore = Semaphore::const_new(1);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let mut lookup = Box::pin(with_permit(&PERMITS, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }));
        tokio::select! {
            _ = &mut lookup => panic!("blocking call ended before release"),
            started = started_rx => started.expect("work started"),
        }
        // A caller dropped while waiting for a permit never runs its work.
        let (ran_tx, mut ran_rx) = tokio::sync::oneshot::channel();
        let mut waiting = Box::pin(with_permit(&PERMITS, move || {
            let _ = ran_tx.send(());
        }));
        assert!(waiting.as_mut().now_or_never().is_none());
        drop(waiting);

        // Dropping the running lookup keeps the permit taken until the blocking call ends.
        drop(lookup);
        assert_eq!(PERMITS.available_permits(), 0);

        release_tx.send(()).expect("still waiting");
        let permit = tokio::time::timeout(Duration::from_secs(5), PERMITS.acquire())
            .await
            .expect("permit returned")
            .expect("never closed");
        drop(permit);
        assert_eq!(PERMITS.available_permits(), 1);
        assert!(ran_rx.try_recv().is_err(), "dropped waiter ran");
    }

    #[test]
    fn of_the_addresses_of_a_name_only_the_public_ones_are_left() {
        // What a name resolves to, and what is left of it. Nothing left is `NotPublic`.
        let cases: [(&[&str], &[&str]); _] = [
            (&["8.8.8.8"], &["8.8.8.8"]),
            (&["8.8.8.8", "10.0.0.5"], &["8.8.8.8"]),
            (&["10.0.0.5", "8.8.8.8"], &["8.8.8.8"]),
            (
                &["::1", "2606:4700::1111", "fd00::1", "1.1.1.1"],
                &["2606:4700::1111", "1.1.1.1"],
            ),
            (&["127.0.0.1", "::1"], &[]),
            (&[], &[]),
        ];
        let addresses = |all: &[&str]| -> Vec<SocketAddr> {
            all.iter()
                .map(|&address| SocketAddr::new(ip(address), 0))
                .collect()
        };
        for (answer, public) in cases {
            let left = public_only(addresses(answer).into_iter()).ok();
            let left = left.map(Iterator::collect::<Vec<_>>);
            let expected = (!public.is_empty()).then(|| addresses(public));
            assert_eq!(left, expected, "{answer:?}");
        }
    }
}
