//! Keep a load going while its caller does something else.

use futures_util::FutureExt;
use icechunk::session::{SessionError, SessionErrorKind};
use tokio::task::JoinSet;

use crate::Result;

/// Run a load until it ends or this future is dropped, even while nothing
/// polls this future.
///
/// Icechunk loads each snapshot, manifest and chunk once. Everyone else who
/// needs it waits, and would wait forever if the first one were not polled
/// anymore. That happens to reads in a buffered stream while the loop that
/// uses them waits for something else.
pub(crate) async fn run<T: Send + 'static>(
    load: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let mut load = Box::pin(load);
    // Nothing waits for a load that ends right away, like that of cached data.
    if let Some(end) = load.as_mut().now_or_never() {
        return end;
    }
    let mut tasks = JoinSet::new();
    tasks.spawn(load);
    let end = tasks.join_next().await.expect("there is one task");
    // The runtime cancels the task when it shuts down.
    end.map_err(|e| SessionError::capture(SessionErrorKind::ConcurrencyError(e)))?
}
