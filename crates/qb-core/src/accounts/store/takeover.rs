use super::*;
pub(crate) struct TakeoverWrites<'a> {
    store: &'a AccountStore,
    committed: bool,
}

impl TakeoverWrites<'_> {
    pub(crate) fn commit(&mut self) {
        self.store.stop_writes();
        self.committed = true;
    }
}

impl Drop for TakeoverWrites<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _guard = self
                .store
                .gate
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.store.writes_stopped.store(false, Ordering::Release);
        }
    }
}

impl AccountStore {
    pub(crate) fn prepare_takeover_writes(&self) -> Result<TakeoverWrites<'_>, StoreError> {
        let _guard = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        if self.writes_stopped.swap(true, Ordering::AcqRel) {
            return Err(StoreError::LeaseUnavailable);
        }
        Ok(TakeoverWrites {
            store: self,
            committed: false,
        })
    }
}
