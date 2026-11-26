//! Reversible incumbent preparation before the Windows lease commit.
use super::*;
use crate::bindings::BindingTable;

struct Preparation<'a> {
    relay: &'a RelayState,
    committed: bool,
}

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.relay.draining.store(false, Ordering::Release);
        }
    }
}

// Drop while the blocking task still owns the write preparations. The async
// admission flag is cleared only after the blocking task has finished unwinding.
struct WriterPreparation<'a> {
    obs: &'a Observability,
    bindings: &'a BindingTable,
    bindings_paused: bool,
    quota_paused: bool,
    committed: bool,
}

impl Drop for WriterPreparation<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if self.bindings_paused {
            self.bindings.cancel_takeover_writes();
        }
        if self.quota_paused && self.obs.cancel_quota_takeover().is_err() {
            tracing::error!("Quota writer unavailable during takeover cancellation");
        }
        self.obs.dashboard().cancel_takeover_pause();
    }
}

impl RelayState {
    pub(crate) fn observability_for_test_or_service(&self) -> &Observability {
        &self.observability
    }

    pub(crate) async fn begin_windows_drain(
        self: &Arc<Self>,
        recipient: Option<u32>,
        timeout: u64,
        managed: bool,
    ) -> Result<axum::response::Response, ()> {
        // Disconnecting the HTTP caller cannot drop preparation while a
        // synchronous worker still owns a temporary write fence.
        let relay = self.clone();
        crate::boxes::spawn(async move {
            relay
                .prepare_windows_drain(recipient, timeout, managed)
                .await
        })
        .await
        .map_err(|_| ())?
    }

    async fn prepare_windows_drain(
        self: &Arc<Self>,
        recipient: Option<u32>,
        timeout: u64,
        managed: bool,
    ) -> Result<axum::response::Response, ()> {
        use crate::platform::service::listener_bank::check_drain_recipient;

        let _gate = self.drain_gate.lock().await;
        if self.is_draining() || self.store.writes_stopped() || !self.observability.worker_healthy()
        {
            return Err(());
        }
        let deadline = check_drain_recipient(recipient, false)
            .map_err(|_| ())?
            .map(tokio::time::Instant::from_std)
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(30));
        self.draining.store(true, Ordering::Release);
        let mut preparation = Preparation {
            relay: self,
            committed: false,
        };

        let reset = tokio::time::timeout_at(deadline, self.quota.prepare_takeover_reset_credits())
            .await
            .map_err(|_| ())?;
        let refresh = tokio::time::timeout_at(deadline, self.tokens.prepare_takeover_refreshes())
            .await
            .map_err(|_| ())??;
        check_drain_recipient(recipient, false).map_err(|_| ())?;
        let obs = self.observability.clone();
        let bindings = self.bindings.clone();
        let store = self.store.clone();
        let relay = self.clone();
        let response = crate::boxes::spawn_blocking(move || {
            // Serialize quota then binding persistence. After either succeeds,
            // every later refusal restores its fence before admission reopens.
            let accounts = store.prepare_takeover_writes()?;
            anyhow::ensure!(
                obs.dashboard().pause_for_takeover(),
                "dashboard already frozen"
            );
            let mut writers = WriterPreparation {
                obs: &obs,
                bindings: &bindings,
                bindings_paused: false,
                quota_paused: false,
                committed: false,
            };
            obs.prepare_quota_takeover()?;
            writers.quota_paused = true;
            bindings.prepare_takeover_writes()?;
            writers.bindings_paused = true;
            let snapshot = bindings.export()?;
            let response = relay.takeover_reply(snapshot, managed);
            anyhow::ensure!(response.status().is_success(), "takeover reply unavailable");
            anyhow::ensure!(obs.worker_healthy(), "observability worker unavailable");
            check_drain_recipient(recipient, true)?;
            writers.committed = true;
            accounts.commit();
            bindings.policies.freeze();
            obs.dashboard().freeze();
            obs.shutdown_replay();
            Ok::<_, anyhow::Error>(response)
        })
        .await
        .map_err(|_| ())?
        .map_err(|_| {
            tracing::warn!("Windows takeover preparation refused; incumbent retained");
        })?;

        reset.commit();
        refresh.commit();
        preparation.committed = true;
        self.set_drain_timeout(timeout);
        self.observability.record_takeover("drain_started");
        self.drain_started.store(true, Ordering::Release);
        self.drain_start_notify.notify_waiters();
        self.drain_ready.store(true, Ordering::Release);
        self.drain_notify.notify_waiters();
        Ok(response)
    }
}
