//! The end of a tenant's access or of a user's: Unix milliseconds as stored, `None` is no end.

use jiff::Timestamp;

use crate::error::ApiError;

/// Whether the end has come at `now`. It has from that very moment on.
pub fn is_over(ends_at: Option<i64>, now: Timestamp) -> bool {
    ends_at.is_some_and(|end| end <= now.as_millisecond())
}

/// The end as a time. Refused when it is none.
pub fn parse(ends_at: Option<i64>) -> Result<Option<Timestamp>, ApiError> {
    ends_at
        .map(Timestamp::from_millisecond)
        .transpose()
        .map_err(|_| ApiError::InvalidRequest("The end date is not a valid time."))
}
