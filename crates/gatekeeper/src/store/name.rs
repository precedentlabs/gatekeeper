//! The rule for names that admins and users choose.

use gk_proto::display;

use crate::error::ApiError;

/// The name without surrounding white space.
pub(super) fn valid(name: &str) -> Result<&str, ApiError> {
    check(name, display::NAME_CHARS).ok_or(ApiError::InvalidRequest(
        "A name has 1 to 100 characters and no control or text direction characters.",
    ))
}

/// The name a user or model is shown with, without surrounding white space. It may be empty.
pub(super) fn display(name: &str) -> Result<&str, ApiError> {
    check_optional(name, 100).ok_or(ApiError::InvalidRequest(
        "A display name has at most 100 characters and no control or text direction characters.",
    ))
}

/// What a model is good for, one line without surrounding white space. It may be empty.
pub(super) fn description(text: &str) -> Result<&str, ApiError> {
    check_optional(text, 1000).ok_or(ApiError::InvalidRequest(
        "A description is one line of at most 1000 characters without control or text direction \
         characters.",
    ))
}

/// Who to ask about a tenant, without surrounding white space. It may be empty.
pub(super) fn contact(text: &str) -> Result<&str, ApiError> {
    check_optional(text, 200).ok_or(ApiError::InvalidRequest(
        "Company, contact and email have at most 200 characters each and no control or text \
         direction characters.",
    ))
}

/// Notes about a tenant, without surrounding white space. They may be empty or have many lines.
pub(super) fn note(text: &str) -> Result<&str, ApiError> {
    let note = text.trim();
    let is_unsafe = |c| c != '\n' && display::is_unsafe(c);
    if note.chars().count() > 2000 || note.contains(is_unsafe) {
        return Err(ApiError::InvalidRequest(
            "A note has at most 2000 characters and no control or text direction characters.",
        ));
    }
    Ok(note)
}

/// The name of a model, here or at an endpoint. Some servers use the path of a file.
pub(super) fn valid_model(name: &str) -> Result<&str, ApiError> {
    check(name, 200).ok_or(ApiError::InvalidRequest(
        "A model name has 1 to 200 characters and no control or text direction characters.",
    ))
}

fn check_optional(text: &str, max: usize) -> Option<&str> {
    if text.trim().is_empty() {
        Some("")
    } else {
        check(text, max)
    }
}

fn check(name: &str, max: usize) -> Option<&str> {
    let name = name.trim();
    let is_valid =
        !name.is_empty() && name.chars().count() <= max && !name.contains(display::is_unsafe);
    is_valid.then_some(name)
}
