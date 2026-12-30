//! Follows the monthly limits of a tunnel's user.

use std::{future, time::Duration};

use gk_proto::{TUNNEL_HOST, limits::MonthlyLimit};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};

use crate::{
    ClientError,
    backoff::Backoff,
    http::Events,
    tunnel::{Current, Tunnel},
};

/// The monthly limits as the server sends them over the current connection.
pub struct LimitsWatch {
    session: watch::Receiver<Current>,
    is_service: bool,
    stream: Stream,
}

/// The stream of one connection, which is opened again when it fails.
struct Stream {
    /// Read during the pauses too, so that the list returned after one is the present one.
    events: Option<Events>,
    /// The newest list, until it is returned.
    newest: Option<Vec<MonthlyLimit>>,
    /// Does not start over within a connection, so that neither a stream that fails after its first
    /// event nor a server that sends one list after another sets the pace.
    backoff: Backoff,
    /// No list is returned and no stream opened before.
    wait_until: Instant,
}

impl Tunnel {
    /// The first [`LimitsWatch::next`] opens the stream at once, or when the tunnel is up.
    pub fn limits(&self) -> LimitsWatch {
        LimitsWatch {
            session: self.session.clone(),
            is_service: self.is_service,
            stream: Stream::new(),
        }
    }
}

impl LimitsWatch {
    /// The limits after each connect, then whenever the server reports a change; `None` when the
    /// tunnel is over. On one connection, the pauses between two lists grow to 30 s, whatever the
    /// server sends; of the lists that come during one, only the newest is returned. A service admin
    /// has no limits, so nothing is asked for one. A stream that fails is logged and opened again.
    /// The newest list is not lost when this future is dropped.
    pub async fn next(&mut self) -> Option<Vec<MonthlyLimit>> {
        if self.is_service {
            // Only fails, once the tunnel is over.
            let _ = self.session.wait_for(|_| false).await;
            return None;
        }
        let current = self.session.clone();
        loop {
            tokio::select! {
                // First: what is left of the last connection does not count any more.
                biased;
                changed = self.session.changed() => {
                    changed.ok()?;
                    self.stream = Stream::new();
                }
                limits = self.stream.next(&current) => return Some(limits),
            }
        }
    }
}

impl Stream {
    fn new() -> Self {
        Self {
            events: None,
            newest: None,
            backoff: Backoff::default(),
            wait_until: Instant::now(),
        }
    }

    /// Never returns without a connection. A pause follows every list and every failure.
    async fn next(&mut self, current: &watch::Receiver<Current>) -> Vec<MonthlyLimit> {
        loop {
            let result = tokio::select! {
                // First: a server that always has more to read does not hold back what is due.
                biased;
                () = sleep_until(self.wait_until), if self.events.is_none() || self.newest.is_some() => {
                    if let Some(limits) = self.newest.take() {
                        self.start_pause();
                        return limits;
                    }
                    let opened = Box::pin(open(current)).await;
                    opened.map(|events| self.events = Some(events))
                }
                read = read(&mut self.events) => read.map(|limits| self.newest = Some(limits)),
            };
            if let Err(error) = result {
                tracing::warn!(%error, "the stream of monthly limits failed");
                self.events = None;
                self.newest = None;
                self.start_pause();
            }
        }
    }

    fn start_pause(&mut self) {
        let (_, wait_ms) = self.backoff.advance();
        self.wait_until = Instant::now() + Duration::from_millis(wait_ms);
    }
}

/// Never returns without a stream.
async fn read(events: &mut Option<Events>) -> Result<Vec<MonthlyLimit>, ClientError> {
    match events {
        Some(events) => events.next().await,
        None => future::pending().await,
    }
}

/// Holds the session only while it opens the stream.
async fn open(current: &watch::Receiver<Current>) -> Result<Events, ClientError> {
    let session = current.borrow().clone();
    let Some(session) = session else {
        return future::pending().await;
    };
    Events::open(&session, TUNNEL_HOST, "/gatekeeper/api/me/budgets/events").await
}
