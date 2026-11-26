use super::*;
impl Observability {
    pub(crate) fn restart_tape_after_cancel(
        &self,
        home: &Path,
        config: &crate::config::RoutingReplayConfig,
    ) -> anyhow::Result<Option<Arc<replay_runtime::Runtime>>> {
        let mut slot = self
            .replay
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_none() || !config.enabled {
            return Ok(None);
        }
        let replay = Arc::new(replay_runtime::Runtime::start_tape(
            &home.join("state/decision-tape-v9"),
            config.disk_limit_mib,
            config.hourly_encoded_byte_limit,
        )?);
        *slot = Some(replay.clone());
        Ok(Some(replay))
    }

    /// Reversible Windows preparation; the caller freezes the dashboard at commit.
    pub(crate) fn prepare_quota_takeover(&self) -> anyhow::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Command::PrepareQuotaTakeover(tx))
            .map_err(|_| anyhow::anyhow!("observability worker unavailable"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("observability worker unavailable"))?
            .map_err(anyhow::Error::msg)
    }

    pub(crate) fn cancel_quota_takeover(&self) -> anyhow::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Command::CancelQuotaTakeover(tx))
            .map_err(|_| anyhow::anyhow!("observability worker unavailable"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("observability worker unavailable"))?
            .map_err(anyhow::Error::msg)
    }
}
