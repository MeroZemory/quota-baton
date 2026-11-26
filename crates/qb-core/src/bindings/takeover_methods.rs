use super::*;
impl BindingTable {
    pub(crate) fn prepare_takeover_writes(&self) -> Result<()> {
        let _mutation = self.mutations.lock().unwrap_or_else(|e| e.into_inner());
        self.flush_with_mode(atomic_write, true)
    }

    pub(crate) fn cancel_takeover_writes(&self) {
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.writes_stopped.store(false, Ordering::Release);
    }
}
