//! The rule for names that admins and users choose.

use crate::{audit::is_unsafe_to_display, error::ApiError};

/// The name without surrounding white space.
pub(super) fn valid(name: &str) -> Result<&str, ApiError> {
    check(name, 100).ok_or(ApiError::InvalidRequest(
        "A name has 1 to 100 characters and no control or text direction characters.",
    ))
}

/// The name of a model, here or at an endpoint. Some servers use the path of a file.
pub(super) fn valid_model(name: &str) -> Result<&str, ApiError> {
    check(name, 200).ok_or(ApiError::InvalidRequest(
        "A model name has 1 to 200 characters and no control or text direction characters.",
    ))
}

fn check(name: &str, max: usize) -> Option<&str> {
    let name = name.trim();
    let is_valid =
        !name.is_empty() && name.chars().count() <= max && !name.contains(is_unsafe_to_display);
    is_valid.then_some(name)
}
