//! CPA transaction entrypoint, selected at the credentials module boundary.
use super::*;

impl TokenGates {
    /// Owns the WHOLE admitted transaction after caller cancellation. No
    /// production fallback exists when the explicit adapter is not installed.
    pub(crate) async fn takeover(
        &self,
        store: Arc<AccountStore>,
        obs: Arc<Observability>,
        request: crate::accounts::takeover::TakeoverRequest,
        dependencies: crate::accounts::takeover::Dependencies,
    ) -> Result<serde_json::Value, crate::accounts::takeover::TakeoverError> {
        use crate::accounts::takeover::{self, Preparation, ReceiptState, TakeoverError};
        #[cfg(any(test, feature = "testkit"))]
        if !crate::accounts::takeover::synthetic_endpoint(dependencies.profile.endpoint()) {
            return Err(TakeoverError::Invalid);
        }
        let activity = self.lifecycle.admit().ok_or(TakeoverError::Unavailable)?;
        let mut this = self.clone();
        this.takeover_context = this
            .takeover_context
            .with_dependencies(dependencies.clone());
        crate::boxes::spawn(async move {
            let _activity = activity;
            // Serialize source snapshots as well as new identities. The account
            // gate below is still shared with every D17 token consumer.
            let _admission = if request.phase == takeover::Phase::Commit {
                Some(this.takeover_context.admission().lock().await)
            } else {
                None
            };
            // prepare is read-only for inspect. Profile GET never refreshes.
            let preparation =
                takeover::prepare(store.clone(), dependencies.clone(), request).await?;
            let journal = match preparation {
                Preparation::Inspect(value) => return Ok(value),
                Preparation::Commit(journal) => *journal,
            };
            if journal.result.is_some() {
                return Ok(takeover::result_value(&journal));
            }
            let gate = this.gate(&journal.account.id).await;
            let guard = gate.lock_owned().await;
            if guard.pending.is_some() || this.lifecycle.stopped() {
                return Err(TakeoverError::Unavailable);
            }
            let install_store = store.clone();
            let install_dependencies = dependencies.clone();
            // The child blocking task retains lifecycle activity if this
            // detached parent is ever aborted, as do existing D17 read tasks.
            let write_activity = this.lifecycle.track_write();
            let journal = crate::boxes::spawn_blocking(move || {
                let _activity = write_activity;
                let _guard = guard;
                takeover::install(&install_store, &install_dependencies, journal)
            })
            .await
            .map_err(|_| TakeoverError::Unavailable)??;
            let receipt = store
                .takeover_receipt(&journal.account.id)?
                .ok_or(TakeoverError::Invalid)?;
            if receipt.operation != journal.operation {
                return Err(TakeoverError::Conflict);
            }
            let mut retry = false;
            let failed_tokens = if journal.provider == Provider::Claude
                && !journal.keep_source
                && journal.retry_of.is_none()
                && receipt.state == ReceiptState::Ready
            {
                let account = store.load(&journal.account.id)?;
                Some((
                    store.takeover_tokens(&account, &journal.operation)?,
                    account.generation,
                ))
            } else {
                None
            };
            match receipt.state {
                ReceiptState::Ready => {
                    let refresh = this
                        .refresh_inner(
                            store.clone(),
                            obs.clone(),
                            journal.account.id.clone(),
                            None,
                            "takeover",
                            RefreshContext {
                                manual_baseline: None,
                                takeover_operation: Some(journal.operation.clone()),
                            },
                        )
                        .await;
                    retry = matches!(
                        refresh,
                        Err(ManualRefreshError::Terminal {
                            outcome: ManualRefreshTerminal::RefreshTokenExpired
                                | ManualRefreshTerminal::InvalidGrant
                        })
                    );
                }
                ReceiptState::Started => return Err(TakeoverError::Uncertain),
                ReceiptState::Installed => return Err(TakeoverError::Unavailable),
                ReceiptState::Finished { .. } | ReceiptState::Superseded => {}
            }
            // A durable receipt, never uncertainty=false, determines completion.
            let finalize_activity = this.lifecycle.track_write();
            let finalized_store = store.clone();
            let old_journal = journal.clone();
            let result = crate::boxes::spawn_blocking(move || {
                let _activity = finalize_activity;
                takeover::finalize(&finalized_store, journal)
            })
            .await
            .map_err(|_| TakeoverError::Unavailable)??;
            if retry
                && let Some((failed, baseline_generation)) = failed_tokens
                && let Some(retry_journal) = this
                    .fresh_claude_retry(
                        store.clone(),
                        dependencies.clone(),
                        &old_journal,
                        &failed,
                        baseline_generation,
                    )
                    .await
            {
                let gate = this.gate(&retry_journal.account.id).await;
                let guard = gate.lock_owned().await;
                if guard.pending.is_some() || this.lifecycle.stopped() {
                    return Err(TakeoverError::Unavailable);
                }
                let install_store = store.clone();
                let install_deps = dependencies.clone();
                let proof = retry_journal.source.clone();
                let activity = this.lifecycle.track_write();
                let retry_journal = crate::boxes::spawn_blocking(move || {
                    let _activity = activity;
                    let _guard = guard;
                    takeover::install_fresh_retry(
                        &install_store,
                        &install_deps,
                        retry_journal,
                        proof,
                    )
                })
                .await
                .map_err(|_| TakeoverError::Unavailable)??;
                let _ = this
                    .refresh_inner(
                        store.clone(),
                        obs,
                        retry_journal.account.id.clone(),
                        None,
                        "takeover",
                        RefreshContext {
                            manual_baseline: None,
                            takeover_operation: Some(retry_journal.operation.clone()),
                        },
                    )
                    .await;
                let activity = this.lifecycle.track_write();
                return crate::boxes::spawn_blocking(move || {
                    let _activity = activity;
                    takeover::finalize(&store, retry_journal)
                })
                .await
                .map_err(|_| TakeoverError::Unavailable)?;
            }
            Ok(result)
        })
        .await
        .map_err(|_| TakeoverError::Unavailable)?
    }

    async fn fresh_claude_retry(
        &self,
        store: Arc<AccountStore>,
        deps: crate::accounts::takeover::Dependencies,
        old: &crate::accounts::takeover::Journal,
        failed: &Tokens,
        baseline_generation: u64,
    ) -> Option<crate::accounts::takeover::Journal> {
        use crate::accounts::takeover::{self, Phase, Preparation, TakeoverRequest};
        // Capture the failed generation before the profile lookup. The normal
        // prepare/install CAS then rejects any account edit during the lookup.
        let current = store.load(&old.account.id).ok()?;
        // Started and Finished are the only two writes allowed between the
        // Ready snapshot and fallback. Any other account edit cancels retry.
        if baseline_generation.checked_add(2) != Some(current.generation)
            || current.identity != old.account.identity
            || store.tokens(&current).ok()?.refresh_token != failed.refresh_token
        {
            return None;
        }
        let source = deps.source.clone();
        let path = old.requested_path.clone();
        let snapshot =
            crate::boxes::spawn_blocking(move || source.snapshot(Provider::Claude, &path))
                .await
                .ok()?
                .ok()?;
        if snapshot.proof == old.source {
            return None;
        }
        let (profile, tokens, _) =
            takeover::identify(Provider::Claude, &snapshot.bytes, deps.profile.as_ref())
                .await
                .ok()?;
        let same_account = matches!(
            (&old.account.identity, &profile.identity),
            (
                crate::accounts::Identity::Claude { account_uuid: old_id, .. },
                crate::accounts::Identity::Claude { account_uuid: new_id, .. },
            ) if old_id == new_id
        );
        if !same_account || tokens.refresh_token == failed.refresh_token {
            return None;
        }
        let mut request = TakeoverRequest {
            provider: Provider::Claude,
            path: old.requested_path.clone(),
            phase: Phase::Inspect,
            inspect_digest: None,
            replace: true,
            keep_source: false,
        };
        let Preparation::Inspect(inspect) =
            takeover::prepare(store.clone(), deps.clone(), request.clone())
                .await
                .ok()?
        else {
            return None;
        };
        if inspect["existing_id"].as_str() != Some(old.account.id.as_str()) {
            return None;
        }
        request.phase = Phase::Commit;
        request.inspect_digest = Some(inspect["inspect_digest"].as_str()?.to_owned());
        let Preparation::Commit(journal) =
            takeover::prepare_fresh_retry(store, deps, request, snapshot.proof.clone())
                .await
                .ok()?
        else {
            return None;
        };
        if journal.source != snapshot.proof
            || journal.account.id != old.account.id
            || journal.expected != Some(current.generation)
        {
            return None;
        }
        let mut journal = *journal;
        journal.retry_of = Some(old.operation.clone());
        Some(journal)
    }
}
