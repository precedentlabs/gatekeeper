//! Follows the monthly limits of a tunnel's user.

use std::time::Duration;

use gk_proto::{TUNNEL_HOST, limits::MonthlyLimit};
use http::Method;
use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};

use crate::{
    http::exchange,
    tunnel::{Current, Tunnel, next_session},
};

const INTERVAL: Duration = Duration::from_mins(5);

/// Asks the server for the monthly limits after each connect and every [`INTERVAL`].
pub struct LimitsWatch {
    session: watch::Receiver<Current>,
    is_service: bool,
    /// When to ask over the current connection again; `None` before the first time.
    ask_at: Option<Instant>,
}

impl Tunnel {
    /// The first [`LimitsWatch::next`] asks at once, or when the tunnel is up.
    pub fn limits(&self) -> LimitsWatch {
        LimitsWatch {
            session: self.session.clone(),
            is_service: self.is_service,
            ask_at: None,
        }
    }
}

impl LimitsWatch {
    /// The next answer of the server; `None` when the tunnel is over. A service admin has no
    /// limits, so nothing is asked for one. A request that fails is logged and made again later.
    pub async fn next(&mut self) -> Option<Vec<MonthlyLimit>> {
        if self.is_service {
            // Only fails, once the tunnel is over.
            let _ = self.session.wait_for(|_| false).await;
            return None;
        }
        loop {
            if let Some(at) = self.ask_at {
                tokio::select! {
                    () = sleep_until(at) => {}
                    _ = self.session.changed() => {}
                }
                self.ask_at = None;
            }
            let session = next_session(&mut self.session).await?;
            let path = "/gatekeeper/api/me/budgets";
            let answer = tokio::select! {
                answer = exchange(&session, TUNNEL_HOST, Method::GET, path, None::<&()>) => answer,
                // The connection or the tunnel is over; `session` must not outlive it.
                _ = self.session.changed() => continue,
            };
            self.ask_at = Some(Instant::now() + INTERVAL);
            match answer {
                Ok(limits) => return Some(limits),
                Err(error) => tracing::warn!(%error, "asking for the monthly limits failed"),
            }
        }
    }
}
