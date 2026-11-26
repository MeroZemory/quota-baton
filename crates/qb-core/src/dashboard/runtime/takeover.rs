use super::*;

impl Runtime {
    pub(crate) fn pause_for_takeover(&self) -> bool {
        let _state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        !self.frozen.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn cancel_takeover_pause(&self) {
        let _state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        self.frozen.store(false, Ordering::Release);
    }
}
