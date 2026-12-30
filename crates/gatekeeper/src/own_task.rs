//! Work of a request that must not end halfway.

use tracing::Instrument as _;

use crate::error::ApiError;

/// Runs `work` to its end: the request is dropped when its client goes away.
pub async fn in_own_task<T: Send + 'static>(
    work: impl Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    // Detached when the request goes away; it ends by itself.
    let task = tokio::spawn(work.in_current_span());
    task.await.map_err(anyhow::Error::from)?
}
