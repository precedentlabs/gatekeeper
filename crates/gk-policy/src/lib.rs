//! Who may use which model, when and how fast.
//!
//! Pure: no I/O and no clock, the current time is passed in.

mod document;
mod graph;

use std::time::Duration;

pub use document::{
    Block, BlockSettings, Counting, Edge, Limit, Policy, PolicySet, Qos, Target, Weekday, Window,
    Windows,
};
pub use graph::{GraphError, GraphRule, validate};
use jiff::ZonedDateTime;

/// Why a request is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denial {
    /// No policy gives the user this model.
    NoAccess,
    /// Outside every time window; `opens` is the next opening in the policy's timezone, if any.
    OutsideWindow { opens: Option<ZonedDateTime> },
    /// Too many requests are running.
    Concurrency,
    /// Too many requests in the last minute.
    Rate { retry_in: Duration },
}
