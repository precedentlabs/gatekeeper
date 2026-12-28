//! Counting of repeated refusals, so that nobody can fill the log or the disk with them.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::Arc,
};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value};

use super::{Actor, Event, Kind, REASON, Record, Severity, cut};

const WINDOW: SignedDuration = SignedDuration::from_secs(60);

/// Beyond this many sources in one window, new ones share one count per kind.
const MAX_SOURCES: usize = 10_000;

/// The [`REASON`] of a count that sources beyond [`MAX_SOURCES`] share.
const OVERFLOW: &str = "too_many_sources";

/// What makes two refusals the same.
#[derive(PartialEq, Eq, Hash)]
pub(super) struct Source {
    kind: Kind,
    severity: Severity,
    ip: Option<IpAddr>,
    user_id: Option<i64>,
    username: Option<Box<str>>,
    reason: Option<Box<str>>,
}

/// The sources whose first refusal was written less than [`WINDOW`] ago.
#[derive(Default)]
pub(super) struct Flood {
    /// Refusals that were not written, by source.
    counts: HashMap<Arc<Source>, i64>,
    /// When each source in `counts` was first seen, oldest first.
    since: VecDeque<(Timestamp, Arc<Source>)>,
}

impl Source {
    pub(super) fn of(event: &Event<'_>) -> Self {
        let reason = event.detail.get(REASON).and_then(Value::as_str);
        Self {
            kind: event.kind,
            severity: event.severity,
            ip: event.actor.ip,
            user_id: event.actor.user_id,
            username: event.actor.username.map(|name| cut(name).into()),
            reason: reason.map(|reason| cut(reason).into()),
        }
    }

    /// The source that stands for all others of its kind.
    fn overflow(&self) -> Self {
        Self {
            kind: self.kind,
            severity: self.severity,
            ip: None,
            user_id: None,
            username: None,
            reason: Some(OVERFLOW.into()),
        }
    }

    /// The entry, written at `now`, for `count` refusals after `since`.
    fn record(&self, now: Timestamp, since: Timestamp, count: i64) -> Record {
        let mut detail = Map::new();
        detail.insert("since".to_owned(), since.as_millisecond().into());
        if let Some(reason) = &self.reason {
            detail.insert(REASON.to_owned(), Value::from(&**reason));
        }
        let event = Event {
            kind: self.kind,
            severity: self.severity,
            actor: Actor {
                user_id: self.user_id,
                username: self.username.as_deref(),
                ip: self.ip,
                ..Actor::default()
            },
            target: None,
            detail,
        };
        Record::new(now, &event, count)
    }
}

impl Flood {
    /// Whether the refusal has to be written at once. If not, it is counted.
    pub(super) fn is_first(&mut self, source: Source, now: Timestamp) -> bool {
        if let Some(count) = self.counts.get_mut(&source) {
            *count += 1;
            return false;
        }
        if self.counts.len() < MAX_SOURCES {
            self.open(source, now, 0);
            return true;
        }
        let overflow = source.overflow();
        if let Some(count) = self.counts.get_mut(&overflow) {
            *count += 1;
        } else {
            self.open(overflow, now, 1);
        }
        false
    }

    /// Ends the windows that are over and returns their counts. One that starts 60 s or more
    /// after `now` is over too: the clock was set back.
    pub(super) fn take_due(&mut self, now: Timestamp) -> Vec<Record> {
        self.take(now, |since| now.duration_since(since).abs() >= WINDOW)
    }

    /// Ends every window.
    pub(super) fn take_all(&mut self, now: Timestamp) -> Vec<Record> {
        self.take(now, |_| true)
    }

    fn open(&mut self, source: Source, now: Timestamp, count: i64) {
        let source = Arc::new(source);
        self.since.push_back((now, Arc::clone(&source)));
        self.counts.insert(source, count);
    }

    fn take(&mut self, now: Timestamp, is_over: impl Fn(Timestamp) -> bool) -> Vec<Record> {
        let mut records = Vec::new();
        while let Some((since, source)) = self.since.pop_front_if(|(since, _)| is_over(*since)) {
            if let Some(count @ 1..) = self.counts.remove(&source) {
                records.push(source.record(now, since, count));
            }
        }
        records
    }

    #[cfg(test)]
    pub(super) fn sources(&self) -> usize {
        self.counts.len()
    }
}
