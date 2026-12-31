//! Keep work going while its caller does something else.

use futures_util::FutureExt;
use icechunk::session::{SessionError, SessionErrorKind};
use tokio::task::{JoinError, JoinSet};

use crate::{Error, Result};

/// Work that goes on while nothing polls it, and ends when this is dropped.
pub(crate) struct Task<T>(JoinSet<Result<T>>);

impl<T: Send + 'static> Task<T> {
    pub fn new(work: impl Future<Output = Result<T>> + Send + 'static) -> Self {
        let mut tasks = JoinSet::new();
        tasks.spawn(work);
        Self(tasks)
    }

    pub async fn end(mut self) -> Result<T> {
        let end = self.0.join_next().await.expect("there is one task");
        end.map_err(cancelled)?
    }
}

/// The runtime cancels its tasks when it shuts down.
pub(crate) fn cancelled(e: JoinError) -> Error {
    SessionError::capture(SessionErrorKind::ConcurrencyError(e)).into()
}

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
    Task::new(load).end().await
}
