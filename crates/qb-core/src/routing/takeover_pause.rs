use super::*;

impl PolicyStore {
    pub(crate) fn pause_for_takeover(&self) -> bool {
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.snapshot().frozen {
            return false;
        }
        self.publish_frozen(true, false);
        true
    }

    pub(crate) fn cancel_takeover_pause(&self) {
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.publish_frozen(false, false);
    }
}
