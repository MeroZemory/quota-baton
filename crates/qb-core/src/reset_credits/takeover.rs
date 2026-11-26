use super::*;
/// Holds admission closed while retained operations finish and ownership moves.
#[must_use]
pub(crate) struct TakeoverResetCreditsGuard<'a> {
    credits: &'a ResetCredits,
    _admission: tokio::sync::RwLockWriteGuard<'a, ()>,
}

impl TakeoverResetCreditsGuard<'_> {
    pub(crate) fn commit(self) {
        // Set permanent closure before releasing the exclusive admission lock.
        self.credits
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl ResetCredits {
    pub(crate) async fn prepare_takeover(&self) -> TakeoverResetCreditsGuard<'_> {
        TakeoverResetCreditsGuard {
            credits: self,
            _admission: self.admission.write().await,
        }
    }
}
