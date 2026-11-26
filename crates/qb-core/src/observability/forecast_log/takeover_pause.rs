use super::*;

impl ForecastLog {
    pub(crate) fn resume_after_takeover_pause(&self) -> Result<()> {
        let mut worker = self
            .worker
            .lock()
            .map_err(|_| anyhow::anyhow!("forecast_log_worker_poisoned"))?;
        ensure!(worker.checkpoint.clean, "forecast_log_close_incomplete");
        worker.checkpoint.clean = false;
        worker.save()?;
        self.closed.store(false, Ordering::Release);
        Ok(())
    }
}
