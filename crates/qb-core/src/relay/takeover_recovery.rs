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
    policy_paused: bool,
    closed_capture: Option<(&'a RelayState, &'a crate::config::RoutingReplayConfig)>,
    committed: bool,
}

impl Drop for WriterPreparation<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if self.policy_paused {
            self.bindings.policies.cancel_takeover_pause();
        }
        if self.bindings_paused {
            self.bindings.cancel_takeover_writes();
        }
        if self.quota_paused && self.obs.cancel_quota_takeover().is_err() {
            tracing::error!("Quota writer unavailable during takeover cancellation");
        }
        self.obs.dashboard().cancel_takeover_pause();
        if let Some((relay, config)) = self.closed_capture {
            relay.resume_capture_after_cancel(config);
        }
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
        use crate::platform::service::listener_bank::{
            check_drain_recipient, commit_drain_recipient,
        };

        let gate = self.drain_gate.lock().await;
        if self.is_draining() || self.store.writes_stopped() || !self.observability.worker_healthy()
        {
            return Err(());
        }
        // Leave time for the 35-second CLI request to receive the reply after
        // preparation. The original socket grant may expire even sooner.
        let request_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let deadline = check_drain_recipient(recipient)
            .map_err(|_| ())?
            .map_or(request_deadline, |grant| request_deadline.min(grant.into()));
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
        check_drain_recipient(recipient).map_err(|_| ())?;
        let obs = self.observability.clone();
        let bindings = self.bindings.clone();
        let store = self.store.clone();
        let relay = self.clone();
        let replay_config = gate.clone();
        let response = crate::boxes::spawn_blocking(move || {
            // Serialize quota then binding persistence. After either succeeds,
            // every later refusal restores its fence before admission reopens.
            let mut accounts = store.prepare_takeover_writes()?;
            anyhow::ensure!(
                obs.dashboard().pause_for_takeover(),
                "dashboard already frozen"
            );
            let mut writers = WriterPreparation {
                obs: &obs,
                bindings: &bindings,
                bindings_paused: false,
                quota_paused: false,
                policy_paused: false,
                closed_capture: None,
                committed: false,
            };
            obs.prepare_quota_takeover()?;
            writers.quota_paused = true;
            bindings.prepare_takeover_writes()?;
            writers.bindings_paused = true;
            let snapshot = bindings.export()?;
            let response = relay.takeover_reply(snapshot, managed);
            anyhow::ensure!(response.status().is_success(), "takeover reply unavailable");
            anyhow::ensure!(
                bindings.policies.pause_for_takeover(),
                "routing policy already frozen"
            );
            writers.policy_paused = true;
            check_drain_recipient(recipient)?;
            writers.closed_capture = Some((&relay, &replay_config));
            obs.shutdown_replay();
            #[cfg(all(feature = "testkit", debug_assertions))]
            relay.synthetic_pause_before_lease(deadline)?;
            anyhow::ensure!(obs.worker_healthy(), "observability worker unavailable");
            commit_drain_recipient(recipient, deadline.into_std(), || {
                writers.committed = true;
                obs.record_takeover("drain_started");
                if recipient.is_some() {
                    relay.release_prepared_lease();
                }
                accounts.commit();
            })?;
            bindings.policies.freeze();
            obs.dashboard().freeze();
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
        self.drain_started.store(true, Ordering::Release);
        self.drain_start_notify.notify_waiters();
        self.drain_ready.store(true, Ordering::Release);
        self.drain_notify.notify_waiters();
        Ok(response)
    }

    fn resume_capture_after_cancel(&self, config: &crate::config::RoutingReplayConfig) {
        if let Some(forecast) = self.observability.forecast_log()
            && forecast.resume_after_takeover_pause().is_err()
        {
            tracing::error!("Forecast writer did not resume after takeover cancellation");
        }
        match self
            .observability
            .restart_tape_after_cancel(self.store.home(), config)
        {
            Ok(Some(replay)) => {
                let accounts = self.store.list();
                let witness = accounts
                    .map_err(|_| crate::bindings::StartupWitnessFailure::AccountsSerialization)
                    .and_then(|accounts| self.bindings.attach_tape(replay.clone(), &accounts));
                if let Err(reason) = witness {
                    replay.startup_witness_failed(reason);
                    tracing::warn!("Decision tape resumed without a complete startup witness");
                }
            }
            Ok(None) => {}
            Err(_) => tracing::error!("Decision tape did not resume after takeover cancellation"),
        }
    }

    #[cfg(all(feature = "testkit", debug_assertions))]
    fn synthetic_pause_before_lease(&self, deadline: tokio::time::Instant) -> anyhow::Result<()> {
        if self.tokens.takeover_context.dependencies().is_none()
            || std::env::var("QB_TEST_TAKEOVER_FAULT").as_deref() != Ok("pause_before_release")
        {
            return Ok(());
        }
        let marker = self.store.home().join("state/test-takeover-prepared");
        let proceed = self.store.home().join("state/test-takeover-proceed");
        // The first attempt arms the test pause. A subsequent attempt in the
        // same fixture sees the existing marker and must use the normal path.
        if marker.exists() {
            return Ok(());
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)?;
        while !proceed.exists() {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "synthetic takeover pause expired"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
