use super::*;
/// Reversible admission pause; existing refreshes and the scheduler stay alive.
#[must_use]
pub(crate) struct TakeoverRefreshGuard(Arc<RefreshLifecycle>);

impl TakeoverRefreshGuard {
    pub(super) fn new(lifecycle: Arc<RefreshLifecycle>) -> Self {
        lifecycle.state.lock().expect("refresh lifecycle").pauses += 1;
        Self(lifecycle)
    }

    pub(crate) fn commit(self) {
        self.0.state.lock().expect("refresh lifecycle").stopped = true;
        self.0.changed.notify_waiters();
    }
}

impl Drop for TakeoverRefreshGuard {
    fn drop(&mut self) {
        self.0.state.lock().expect("refresh lifecycle").pauses -= 1;
        self.0.changed.notify_waiters();
    }
}

impl TokenGates {
    /// Cancellation or failure releases only this caller's pause. Commit after
    /// the takeover can no longer return ownership to this process.
    pub(crate) async fn prepare_takeover_refreshes(&self) -> Result<TakeoverRefreshGuard, ()> {
        let guard = TakeoverRefreshGuard::new(self.lifecycle.clone());
        self.join_refreshes().await?;
        Ok(guard)
    }
}
