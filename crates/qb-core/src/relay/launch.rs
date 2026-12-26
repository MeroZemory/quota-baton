//! D22 catalog observations use the relay's client and credential owner.
use super::*;
use crate::catalog::{CatalogError, KnownCatalog, Observation, RefreshFailure, RefreshMode};

const CATALOG_DEADLINE: Duration = Duration::from_secs(15);
const BOUND_STALE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// Read-only bounded D22 metadata side copy; never reserialize an input body.
/// Complete malformed/duplicate-key metadata is rejected. Streaming prefixes
/// may expose a model before the rest of the JSON arrives, as C8 already does.
pub(super) fn request_model(headers: &HeaderMap, prefix: &[u8]) -> Result<String, ()> {
    use std::io::{Cursor, Read};
    let mut encodings = headers.get_all("content-encoding").iter();
    let encoding = encodings
        .next()
        .map(|value| value.to_str().map(str::trim))
        .transpose()
        .map_err(|_| ())?;
    if encodings.next().is_some() {
        return Err(());
    }
    let prefix = &prefix[..prefix.len().min(upload::PEEK_LIMIT)];
    let encoding = encoding.unwrap_or("identity").to_ascii_lowercase();
    let mut decoded = Vec::new();
    let bytes = if encoding == "identity" {
        prefix
    } else {
        let reader: Box<dyn Read> = match encoding.as_str() {
            "zstd" => {
                let mut decoder =
                    zstd::stream::read::Decoder::new(Cursor::new(prefix)).map_err(|_| ())?;
                decoder.window_log_max(23).map_err(|_| ())?;
                Box::new(decoder)
            }
            "gzip" => Box::new(flate2::read::GzDecoder::new(Cursor::new(prefix))),
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(Cursor::new(prefix))),
            "br" => {
                // Match the relay side decoders: reject the large-window
                // extension before the library can allocate its ring buffer.
                if prefix.first().is_some_and(|byte| byte & 0x7f == 0x11) {
                    return Err(());
                }
                Box::new(brotli::Decompressor::new(Cursor::new(prefix), 4096))
            }
            _ => return Err(()),
        };
        // A compressed prefix can end before the input stream does. Keep only
        // bounded decoded metadata, even when the side decoder reaches EOF.
        let _ = reader
            .take(upload::PEEK_LIMIT as u64)
            .read_to_end(&mut decoded);
        decoded.as_slice()
    };
    #[derive(serde::Deserialize)]
    struct Model {
        model: Option<String>,
    }
    let model = match serde_json::from_slice::<Model>(bytes) {
        Ok(value) => value.model,
        Err(error) if error.is_eof() => session::head_model(bytes),
        Err(_) => return Err(()),
    };
    model
        .filter(|model| crate::catalog::valid_model_id(model))
        .ok_or(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRequest {
    pub model: Option<String>,
    #[serde(default)]
    pub model_is_explicit: bool,
    pub account_pref: Option<String>,
    pub resume_id: Option<String>,
    #[serde(default)]
    pub move_for_model: bool,
    /// Authenticated launcher intent only; plain issuance preserves policy.
    #[serde(default)]
    pub urgent: bool,
}

pub use qb_proto::admin_launch::LaunchReply;

#[derive(Clone, Debug)]
pub enum LaunchError {
    Invalid,
    Unavailable,
    ModelLimited {
        retry_after: u64,
        earliest_account: String,
        reset_at: chrono::DateTime<chrono::Utc>,
    },
    ConsentRequired,
    UnsupportedModel,
    Capacity,
    Store,
}
impl LaunchError {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::ConsentRequired | Self::UnsupportedModel => StatusCode::CONFLICT,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid => "invalid_launch",
            Self::Unavailable | Self::ModelLimited { .. } => "launch_unavailable",
            Self::ConsentRequired => "model_move_consent_required",
            Self::UnsupportedModel => "model_not_supported",
            Self::Capacity => "launch_capacity",
            Self::Store => "launch_store_error",
        }
    }
    pub fn message(&self) -> &'static str {
        crate::launch_diagnostics::summary(self.code(), crate::launch_diagnostics::korean())
            .expect("known launch code")
    }
}

/// Catalog assignment is independent of quota readiness (R27.1).
pub(crate) fn catalog_assignable(account: &Account) -> bool {
    if account.user_state != UserState::Active
        || account.drain
        || matches!(
            account.health,
            crate::accounts::Health::NeedsRelogin { .. }
                | crate::accounts::Health::PlanWithoutClaudeCode
        )
    {
        return false;
    }
    account.provider != Provider::Claude || account.plan.as_deref() != Some("free")
}

/// A draining account takes no new conversation but keeps its own (C7), so
/// its catalog must stay readable for them, also after a core restart.
fn catalog_fetchable(account: &Account, existing: bool) -> bool {
    if existing && account.drain {
        let mut bound = account.clone();
        bound.drain = false;
        return catalog_assignable(&bound);
    }
    catalog_assignable(account)
}

/// `owner` is the bound account of a resume when only a limit blocks it for
/// this model. It is outside `entitlements`, because it is no destination.
fn model_limited_launch(
    runtime: &crate::account_runtime::AccountRuntime,
    candidates: &[crate::bindings::Candidate],
    entitlements: &crate::bindings::LaunchEntitlements,
    owner: Option<&str>,
    model: Option<&str>,
) -> Option<LaunchError> {
    let model = model?;
    let now = chrono::Utc::now();
    let entitled: Vec<_> = candidates
        .iter()
        .filter(|c| {
            owner == Some(c.account.id.as_str())
                || (catalog_assignable(&c.account)
                    && entitlements
                        .get(&c.account.id)
                        .is_some_and(|models| models.contains(model)))
        })
        .collect();
    if entitled.is_empty() {
        return None;
    }
    // Require applicable quota evidence for every entitled account. A different
    // model's window or a non-quota failure must not supply this recovery time.
    let resets: Option<Vec<_>> = entitled
        .into_iter()
        .map(|c| {
            if !c.account.eligible_at(Some(model), now)
                && !notices::quota_applies(&c.account, Some(model))
            {
                return None;
            }
            runtime
                .model_limited_until(&c.account, Some(model), now)
                .map(|reset| (reset, c.account.id.clone()))
        })
        .collect();
    let (reset_at, earliest_account) = resets?.into_iter().min()?;
    Some(LaunchError::ModelLimited {
        retry_after: reset_at.signed_duration_since(now).num_seconds().max(1) as u64,
        earliest_account,
        reset_at,
    })
}

fn validate_issue_request(request: &LaunchRequest, port: u16) -> Result<(), LaunchError> {
    let identifier = |value: &str| {
        !value.is_empty()
            && value.len() <= 240
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    };
    if port == 0
        || request
            .model
            .as_ref()
            .is_some_and(|m| !crate::catalog::valid_model_id(m))
        || (request.model_is_explicit && request.model.is_none())
        || request.resume_id.as_ref().is_some_and(|id| !identifier(id))
        || request.account_pref.as_ref().is_some_and(|name| {
            name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control)
        })
    {
        return Err(LaunchError::Invalid);
    }
    Ok(())
}

/// Match exact local IDs or labels as one namespace, never prefix/first match.
/// Resolve against all Codex accounts, including currently unusable accounts:
/// an unambiguous but unusable preference remains a preference, not a pin.
fn resolve_issue_preference<'a>(
    preference: Option<&str>,
    accounts: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<Option<String>, LaunchError> {
    let Some(preference) = preference else {
        return Ok(None);
    };
    let matches: BTreeSet<_> = accounts
        .filter(|(id, label)| *id == preference || *label == preference)
        .map(|(id, _)| id)
        .collect();
    if matches.len() != 1 {
        return Err(LaunchError::Invalid);
    }
    Ok(matches.first().map(|id| (*id).to_owned()))
}

fn issue_anchor() -> Result<String, LaunchError> {
    use rand::TryRngCore;
    // Independent random namespace, never derived from the secret routing token.
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| LaunchError::Store)?;
    let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("launch:{suffix}"))
}

fn issue_binding_error(error: crate::bindings::LaunchError) -> LaunchError {
    use crate::bindings::LaunchError as B;
    match error {
        B::InvalidMetadata | B::AnchorConflict => LaunchError::Invalid,
        B::ConsentRequired => LaunchError::ConsentRequired,
        B::ModelUnsupported => LaunchError::UnsupportedModel,
        B::Capacity => LaunchError::Capacity,
        B::Retired => LaunchError::Store,
        B::UnknownLaunch
        | B::NoEligibleAccount
        | B::EntitlementsUnknown
        | B::Busy
        | B::MoveGuard
        | B::PolicyBlocked
        | B::BindingChanged => LaunchError::Unavailable,
    }
}

fn issue_token_error(error: crate::launch_tokens::LaunchTokenError) -> LaunchError {
    if error == crate::launch_tokens::LaunchTokenError::Capacity {
        LaunchError::Capacity
    } else {
        LaunchError::Store
    }
}

/// Private issuance transaction. No plaintext token is published until success.
/// The pin prevents expiry during a long durable write; every failure/unwind
/// drops the pin and erases the unpublished registry entry. No binding undo.
struct PendingIssue {
    registry: crate::launch_tokens::LaunchTokenRegistry,
    token: crate::launch_tokens::LaunchToken,
    pin: Option<crate::launch_tokens::LaunchPin>,
    published: bool,
    box_scope: Option<crate::boxes::BoxScope>,
}
impl PendingIssue {
    fn new(
        registry: crate::launch_tokens::LaunchTokenRegistry,
        anchor: &str,
    ) -> Result<Self, LaunchError> {
        Self::new_with_scope(registry, anchor, None)
    }

    fn new_scoped(
        registry: crate::launch_tokens::LaunchTokenRegistry,
        anchor: &str,
        scope: crate::boxes::BoxScope,
    ) -> Result<Self, LaunchError> {
        Self::new_with_scope(registry, anchor, Some(scope))
    }

    fn new_with_scope(
        registry: crate::launch_tokens::LaunchTokenRegistry,
        anchor: &str,
        box_scope: Option<crate::boxes::BoxScope>,
    ) -> Result<Self, LaunchError> {
        let metadata = crate::launch_tokens::LaunchMetadata {
            binding_anchor_key: anchor.to_owned(),
            advertised_models: BTreeSet::new(),
        };
        let token = match &box_scope {
            Some(scope) => registry.issue_scoped(metadata, scope.clone()),
            None => registry.issue(metadata),
        }
        .map_err(issue_token_error)?;
        let mut pending = Self {
            registry,
            token,
            pin: None,
            published: false,
            box_scope,
        };
        pending.pin = Some(
            pending
                .registry
                .get_or_pin_scoped(pending.token.expose_secret(), pending.box_scope.as_ref())
                .map_err(issue_token_error)?,
        );
        Ok(pending)
    }

    /// Only the final synchronous handoff: no token/store mutation or guard Drop
    /// inside the registry gate. Failure leaves this whole pending owner intact.
    fn publish_scoped(
        &mut self,
        boxes: &crate::boxes::BoxRegistry,
        operation: &crate::issue_operation::IssueOperation,
    ) -> Result<(), LaunchError> {
        let scope = self.box_scope.clone().ok_or(LaunchError::Unavailable)?;
        boxes
            .try_with_active_scope(&scope, || {
                if !operation.can_reply() {
                    return Err(LaunchError::Unavailable);
                }
                self.published = true;
                Ok(())
            })
            .map_err(|_| LaunchError::Unavailable)?
    }
}

impl Drop for PendingIssue {
    fn drop(&mut self) {
        self.pin.take();
        if !self.published {
            self.registry.discard_unpublished(&self.token);
        }
    }
}

use std::collections::BTreeMap;

const ISSUE_CATALOG_BUDGET: Duration = Duration::from_secs(8);
const ISSUE_CATALOG_CONCURRENCY: usize = 4;

/// One deadline for the whole collection, including queued catalogs. A timed-out
/// batch is unusable for placement; completed partial observations stay in cache.
/// Buffered futures are directly owned here: dropping this future cancels them.
async fn collect_issue_catalogs<T, F, Fut>(
    ids: impl IntoIterator<Item = String>,
    bound: Option<&str>,
    deadline: tokio::time::Instant,
    mut fetch: F,
) -> Result<BTreeMap<String, T>, LaunchError>
where
    F: FnMut(String, bool) -> Fut,
    Fut: std::future::Future<Output = Result<T, ()>>,
{
    use futures_util::{StreamExt, stream};
    let collect = async {
        let pending = stream::iter(ids)
            .map(|id| {
                let existing = bound == Some(id.as_str());
                let future = fetch(id.clone(), existing);
                async move { (id, existing, future.await) }
            })
            .buffer_unordered(ISSUE_CATALOG_CONCURRENCY);
        tokio::pin!(pending);
        let mut observed = BTreeMap::new();
        loop {
            // timeout_at alone can accept an immediately-ready future after its
            // deadline. Check before polling/refilling and after every result.
            if tokio::time::Instant::now() >= deadline {
                return Err(LaunchError::Unavailable);
            }
            let next = pending.next().await;
            if tokio::time::Instant::now() >= deadline {
                return Err(LaunchError::Unavailable);
            }
            let Some((id, existing, result)) = next else {
                return Ok(observed);
            };
            match result {
                Ok(catalog) => {
                    observed.insert(id, catalog);
                }
                // An unknown bound catalog must never authorize a move.
                Err(()) if existing => return Err(LaunchError::Unavailable),
                Err(()) => {}
            }
        }
    };
    tokio::time::timeout_at(deadline, collect)
        .await
        .map_err(|_| LaunchError::Unavailable)?
}

#[cfg(test)]
mod issue_budget_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Active(Arc<AtomicUsize>);
    impl Drop for Active {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    fn ids(count: usize) -> Vec<String> {
        (0..count).map(|i| format!("a{i}")).collect()
    }

    #[tokio::test]
    async fn issue_budget_limits_concurrency_and_collects_every_success() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let observed = collect_issue_catalogs(
            ids(13),
            None,
            tokio::time::Instant::now() + Duration::from_secs(2),
            |id, existing| {
                assert!(!existing);
                let active = active.clone();
                let peak = peak.clone();
                async move {
                    let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                    let _guard = Active(active);
                    peak.fetch_max(count, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    Ok::<_, ()>(id)
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(observed.len(), 13);
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn issue_budget_timeout_discards_partial_set_and_drops_inflight() {
        let active = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let result = collect_issue_catalogs(
            ids(64),
            None,
            tokio::time::Instant::now() + Duration::from_millis(25),
            |id, _| {
                let active = active.clone();
                let started = started.clone();
                async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = Active(active);
                    if id == "a0" {
                        return Ok::<_, ()>(BTreeSet::<String>::new());
                    }
                    std::future::pending().await
                }
            },
        )
        .await;
        assert!(matches!(result, Err(LaunchError::Unavailable)));
        assert_eq!(started.load(Ordering::SeqCst), 5);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn issue_budget_unknown_is_absent_known_empty_is_present_and_bound_is_required() {
        let observed = collect_issue_catalogs(
            vec!["unknown".into(), "empty".into()],
            None,
            tokio::time::Instant::now() + Duration::from_secs(2),
            |id, _| async move {
                if id == "unknown" {
                    Err(())
                } else {
                    Ok(BTreeSet::<String>::new())
                }
            },
        )
        .await
        .unwrap();
        assert!(!observed.contains_key("unknown"));
        assert!(observed.get("empty").unwrap().is_empty());
        let result = collect_issue_catalogs(
            vec!["bound".into()],
            Some("bound"),
            tokio::time::Instant::now() + Duration::from_secs(2),
            |_, existing| async move {
                assert!(existing);
                Err::<(), _>(())
            },
        )
        .await;
        assert!(matches!(result, Err(LaunchError::Unavailable)));
    }

    #[tokio::test]
    async fn issue_budget_expired_deadline_never_starts_even_ready_catalogs() {
        let started = AtomicUsize::new(0);
        let result = collect_issue_catalogs(ids(64), None, tokio::time::Instant::now(), |_, _| {
            started.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok::<_, ()>(()))
        })
        .await;
        assert!(matches!(result, Err(LaunchError::Unavailable)));
        assert_eq!(started.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn issue_budget_caller_cancellation_drops_owned_catalog_futures() {
        let active = Arc::new(AtomicUsize::new(0));
        let collect = collect_issue_catalogs(
            ids(64),
            None,
            tokio::time::Instant::now() + Duration::from_secs(8),
            |_, _| {
                let active = active.clone();
                async move {
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = Active(active);
                    std::future::pending::<Result<(), ()>>().await
                }
            },
        );
        let mut collect = Box::pin(collect);
        // Poll exactly once with a no-op waker. No timer sleeps or spawned tasks.
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        assert!(std::future::Future::poll(collect.as_mut(), &mut context).is_pending());
        assert_eq!(active.load(Ordering::SeqCst), 4);
        drop(collect);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }
}

#[derive(Clone)]
pub(super) struct LaunchIngress {
    pub(super) pin: Option<Arc<crate::launch_tokens::LaunchPin>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use qb_testkit::{ScriptedResponse, ScriptedUpstream};
    use serde_json::json;
    use std::{fs, path::Path};

    mod handover_tests;
    mod limited_owner;
    mod r30_acceptance;
    mod scoped_issue_tests;

    #[tokio::test]
    async fn launch_keepalive_retains_new_side_after_64h_but_stops_at_expiry() {
        use crate::launch_tokens::LaunchTokenRegistry;
        let mut f = Fixture::new().await;
        let start = Instant::now();
        let hours = Arc::new(AtomicU64::new(0));
        let clock = hours.clone();
        Arc::get_mut(&mut f.relay).unwrap().launch_tokens =
            LaunchTokenRegistry::with_test_clock(move || {
                start + Duration::from_secs(clock.load(Ordering::SeqCst) * 3600)
            });
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        let first = f
            .relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await
            .unwrap();
        let token = issued_handle(&first);
        let anchor = f
            .relay
            .launch_tokens
            .get_or_pin(token)
            .unwrap()
            .metadata()
            .binding_anchor_key;
        let main = "codex:12345678-1234-4234-8234-123456789abc";
        let side = "codex:12345678-1234-4234-8234-123456789abd";
        f.relay
            .bindings
            .resolve_launch(Some(&anchor), Some(main), chrono::Utc::now())
            .unwrap();
        let mut config = Config::default();
        config.server.data_port = 0;
        config.server.admin_port = 0;
        let mut servers = crate::http::spawn_with_routes(
            &config,
            crate::local_secrets::LocalSecrets {
                client_key: "synthetic-client".into(),
                admin_token: "synthetic-admin".into(),
            },
            crate::relay::router(f.relay.clone()),
            Router::new(),
        )
        .await
        .unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let request = |handle: &str| {
            client.post(format!(
                "http://{}/l/{handle}/v1/qb/keepalive",
                servers.data_addr
            ))
        };
        let ping = |handle: &str| {
            let response = request(handle)
                .bearer_auth("synthetic-client")
                .header("session-id", &main[6..])
                .send();
            async move { response.await.unwrap() }
        };
        let calls = f.upstream.state.requests().len();
        assert_eq!(
            request(token).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(ping("missing").await.status(), StatusCode::UNAUTHORIZED);
        let orphan = f
            .relay
            .launch_tokens
            .issue(crate::launch_tokens::LaunchMetadata {
                binding_anchor_key: "launch:detached".into(),
                advertised_models: BTreeSet::new(),
            })
            .unwrap();
        for hour in (4..=64).step_by(4) {
            hours.store(hour, Ordering::SeqCst);
            if hour == 20 {
                assert_eq!(
                    ping(orphan.expose_secret()).await.status(),
                    StatusCode::UNAUTHORIZED
                );
            }
            if hour == 24 {
                assert!(
                    f.relay
                        .launch_tokens
                        .get_or_pin(orphan.expose_secret())
                        .is_err()
                );
            }
            assert_eq!(ping(token).await.status(), StatusCode::NO_CONTENT);
        }
        let pin = f.relay.launch_tokens.get_or_pin(token).unwrap();
        let resolved = f
            .relay
            .bindings
            .resolve_launch(
                Some(&pin.metadata().binding_anchor_key),
                Some(side),
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(resolved.canonical_key, main);
        assert_eq!(resolved.account, first.account);
        drop(pin);
        hours.store(88, Ordering::SeqCst);
        assert_eq!(ping(token).await.status(), StatusCode::UNAUTHORIZED);
        assert!(f.relay.launch_tokens.get_or_pin(token).is_err());
        let expired = LaunchIngress { pin: None };
        let resolve = |key| {
            f.relay.resolve_data_launch(
                Some(&expired),
                Some(key),
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
        };
        assert_eq!(resolve(main).await.unwrap().unwrap().account, first.account);
        assert!(matches!(
            resolve("codex:12345678-1234-4234-8234-123456789abe").await,
            Err(DataLaunchError::Relaunch)
        ));
        assert_eq!(f.upstream.state.requests().len(), calls);
        servers.shutdown();
        (&mut servers.data_task).await.unwrap().unwrap();
        (&mut servers.admin_task).await.unwrap().unwrap();
    }

    #[test]
    fn request_model_bounds_compressed_metadata_windows() {
        use std::io::Write;
        let json = br#"{"model":"gpt-synthetic","input":[]}"#;
        for encoding in ["gzip", "deflate", "br", "zstd"] {
            let encoded = match encoding {
                "gzip" => {
                    let mut writer =
                        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                    writer.write_all(json).unwrap();
                    writer.finish().unwrap()
                }
                "deflate" => {
                    let mut writer =
                        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                    writer.write_all(json).unwrap();
                    writer.finish().unwrap()
                }
                "br" => {
                    let mut output = Vec::new();
                    {
                        let mut writer = brotli::CompressorWriter::new(&mut output, 4096, 4, 22);
                        writer.write_all(json).unwrap();
                    }
                    output
                }
                _ => zstd::stream::encode_all(std::io::Cursor::new(json), 1).unwrap(),
            };
            let mut headers = HeaderMap::new();
            headers.insert("content-encoding", encoding.parse().unwrap());
            assert_eq!(
                request_model(&headers, &encoded).unwrap(),
                "gpt-synthetic",
                "{encoding}"
            );
        }
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "br".parse().unwrap());
        assert!(request_model(&headers, &[0x11, 0xff, 0xff, 0xff]).is_err());
    }

    struct Fixture {
        _root: tempfile::TempDir,
        cpa: std::path::PathBuf,
        relay: Arc<RelayState>,
        upstream: ScriptedUpstream,
        id: String,
    }
    fn credential(version: u8) -> serde_json::Value {
        json!({"type":"codex","email":"catalog@example.invalid","account_id":"catalog-account",
            "access_token":format!("catalog-synthetic-access-{version}"),
            "refresh_token":"catalog-synthetic-refresh","expired":"2099-01-01T00:00:00Z",
            "last_refresh":format!("2026-10-2{version}T00:00:00Z")})
    }
    impl Fixture {
        async fn new() -> Self {
            Self::build(false).await
        }

        /// D44: usage polls also go to the scripted upstream.
        async fn with_usage_fake() -> Self {
            Self::build(true).await
        }

        async fn build(usage: bool) -> Self {
            let base = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".work/r11-catalog-tests");
            fs::create_dir_all(&base).unwrap();
            let root = qb_testkit::fixture::tempdir_in(base).unwrap();
            let home = qb_testkit::fixture::home_in(root.path()).unwrap().keep();
            let cpa = root.path().join("synthetic-cpa");
            fs::create_dir_all(&cpa).unwrap();
            fs::write(
                cpa.join("account.json"),
                serde_json::to_vec(&credential(0)).unwrap(),
            )
            .unwrap();
            let store = Arc::new(AccountStore::acquire(&home).unwrap());
            crate::platform::seed_account_fixtures(
                &store,
                &cpa,
                &["codex:catalog@example.invalid".into()],
                false,
            )
            .unwrap();
            let id = store.list().unwrap()[0].id.clone();
            let upstream = ScriptedUpstream::start().await.unwrap();
            let mut config = Config::default();
            config.upstream.codex_base = upstream.url.clone();
            if usage {
                config.upstream.codex_usage_base = upstream.url.clone();
            }
            let obs = Arc::new(Observability::new(&home, None).unwrap());
            let relay = Arc::new(
                RelayState::new(store, &config, obs, Arc::new(DebugPins::default())).unwrap(),
            );
            Self {
                _root: root,
                cpa,
                relay,
                upstream,
                id,
            }
        }
        fn reply(&self, status: StatusCode, value: serde_json::Value) {
            self.upstream
                .state
                .push(ScriptedResponse::json(status, value.to_string()));
        }
    }

    #[tokio::test]
    async fn catalog_singleflight_preserves_provider_capabilities_and_credential_headers() {
        let f = Fixture::new().await;
        let raw = json!({"models":[{"slug":"synthetic-model","tools":{"image":true},"display_name":"Synthetic"}],"capabilities":{"daybreak":true}});
        let mut response = ScriptedResponse::json(StatusCode::OK, raw.to_string());
        response.chunks[0].0 = Duration::from_millis(100);
        f.upstream.state.push(response);
        let (a, b) = tokio::join!(
            f.relay.launch_catalog(&f.id, true, false),
            f.relay.launch_catalog(&f.id, true, false)
        );
        assert_eq!(a.unwrap().raw(), &raw);
        assert!(b.unwrap().supported().contains("synthetic-model"));
        let calls = f.upstream.state.requests();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].path_and_query, "/models?client_version=0.170.0");
        assert_eq!(
            calls[0].headers["authorization"],
            "Bearer catalog-synthetic-access-0"
        );
        assert_eq!(calls[0].headers["chatgpt-account-id"], "catalog-account");
        assert!(
            calls[0].headers["user-agent"]
                .to_str()
                .unwrap()
                .starts_with("quota-baton/")
        );
    }

    #[tokio::test]
    async fn catalog_failures_do_not_become_empty_or_admit_new_placements_with_stale_evidence() {
        let f = Fixture::new().await;
        f.reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error":"synthetic"}),
        );
        assert!(f.relay.launch_catalog(&f.id, false, false).await.is_err());
        f.reply(
            StatusCode::OK,
            json!({"models":[{"slug":"synthetic-model"}]}),
        );
        assert!(
            f.relay
                .launch_catalog(&f.id, true, false)
                .await
                .unwrap()
                .supported()
                .contains("synthetic-model")
        );
        f.reply(StatusCode::BAD_GATEWAY, json!({"error":"synthetic"}));
        assert!(
            f.relay
                .launch_catalog(&f.id, true, true)
                .await
                .unwrap()
                .supported()
                .contains("synthetic-model")
        );
        assert!(f.relay.launch_catalog(&f.id, false, false).await.is_err());
        assert_eq!(f.upstream.state.requests().len(), 3);
        f.reply(StatusCode::OK, json!({"models":[]}));
        assert!(
            f.relay
                .launch_catalog(&f.id, true, false)
                .await
                .unwrap()
                .supported()
                .is_empty()
        );
    }

    #[cfg(windows)]
    #[path = "linked_reload.rs"]
    mod linked_reload;

    #[tokio::test]
    async fn catalog_rejects_oversized_and_malformed_data_without_upstream_shopping() {
        let f = Fixture::new().await;
        f.upstream.state.push(ScriptedResponse::json(
            StatusCode::OK,
            "x".repeat(crate::catalog::MAX_RAW_BYTES + 1),
        ));
        assert!(f.relay.launch_catalog(&f.id, true, false).await.is_err());
        f.reply(StatusCode::OK, json!({"models":[{"slug":"bad model"}]}));
        assert!(f.relay.launch_catalog(&f.id, true, false).await.is_err());
        assert_eq!(f.upstream.state.requests().len(), 2);
    }

    #[tokio::test]
    async fn launch_body_keeps_pin_through_frames_and_preserves_trailers_then_releases_at_eof() {
        use http_body_util::{BodyExt, StreamBody};
        let registry = crate::launch_tokens::LaunchTokenRegistry::default();
        let token = registry
            .issue(crate::launch_tokens::LaunchMetadata {
                binding_anchor_key: "codex:synthetic-anchor".into(),
                advertised_models: BTreeSet::new(),
            })
            .unwrap();
        let pin = Arc::new(registry.get_or_pin(token.expose_secret()).unwrap());
        let weak = Arc::downgrade(&pin);
        let mut trailers = HeaderMap::new();
        trailers.insert("x-synthetic-trailer", HeaderValue::from_static("kept"));
        let stream = futures_util::stream::iter([
            Ok::<_, std::io::Error>(hyper::body::Frame::data(Bytes::from_static(b"unaltered"))),
            Ok(hyper::body::Frame::trailers(trailers)),
        ]);
        let response = Response::new(axum::body::Body::new(StreamBody::new(stream)));
        let mut body = pin_body(response, Some(pin)).into_body();
        assert!(weak.upgrade().is_some());
        assert_eq!(
            body.frame().await.unwrap().unwrap().into_data().unwrap(),
            "unaltered"
        );
        assert!(weak.upgrade().is_some());
        assert_eq!(
            body.frame()
                .await
                .unwrap()
                .unwrap()
                .into_trailers()
                .unwrap()["x-synthetic-trailer"],
            "kept"
        );
        assert!(body.frame().await.is_none());
        assert!(
            weak.upgrade().is_none(),
            "EOF releases activity even while the body object remains alive"
        );
        let pin = Arc::new(registry.get_or_pin(token.expose_secret()).unwrap());
        let weak = Arc::downgrade(&pin);
        let body = pin_body(Response::new(axum::body::Body::empty()), Some(pin));
        assert!(weak.upgrade().is_some());
        drop(body);
        assert!(weak.upgrade().is_none(), "cancel releases activity");
    }
    fn issue_request(model: Option<&str>) -> LaunchRequest {
        LaunchRequest {
            model: model.map(str::to_owned),
            model_is_explicit: false,
            account_pref: None,
            resume_id: None,
            move_for_model: false,
            urgent: false,
        }
    }
    fn issued_handle(reply: &LaunchReply) -> &str {
        reply
            .base_url
            .split("/l/")
            .nth(1)
            .unwrap()
            .strip_suffix("/v1")
            .unwrap()
    }
    #[tokio::test]
    async fn r31_scoped_menu_refreshes_and_new_model_launch_survives_restart() {
        use axum::{Json, Router, extract::Query, routing::get};
        use std::collections::BTreeMap;
        use tokio::net::TcpListener;

        let f = Fixture::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = Config::default();
        config.upstream.codex_base = format!("http://{}", listener.local_addr().unwrap());
        let provider = Router::new().route(
            "/models",
            get(|Query(query): Query<BTreeMap<String, String>>| async move {
                let version = query.get("client_version").map(String::as_str);
                let mut models = vec![json!({"slug":"common"})];
                if matches!(version, Some("0.171.0" | "0.172.0")) {
                    models.push(json!({"slug":"gpt-6.2-sol"}));
                }
                Json(json!({"models": models, "fixture_version": version}))
            }),
        );
        let upstream = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let make_relay = || {
            Arc::new(
                RelayState::new(
                    f.relay.store.clone(),
                    &config,
                    f.relay.observability.clone(),
                    Arc::new(DebugPins::default()),
                )
                .unwrap(),
            )
        };
        let relay = make_relay();
        let initial = relay.launch_catalog(&f.id, false, false).await.unwrap();
        assert_eq!(initial.client_version(), Some("0.170.0"));
        assert_eq!(initial.raw()["fixture_version"], "0.170.0");
        assert!(!initial.supported().contains("gpt-6.2-sol"));
        let launch = relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = super::super::router(relay.clone());
        let core = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let menu_url = format!("http://{address}/l/{}/v1/models", issued_handle(&launch));
        let value: serde_json::Value = client
            .get(&menu_url)
            .query(&[("client_version", "0.171.0")])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["fixture_version"], "0.171.0");
        assert_eq!(value["models"][1]["slug"], "gpt-6.2-sol");
        let model = relay
            .issue_launch(issue_request(Some("gpt-6.2-sol")), 10200)
            .await
            .unwrap();
        assert_eq!(model.account, f.id);
        assert_eq!(model.model.as_deref(), Some("gpt-6.2-sol"));
        for older in ["0.169.0", "0.999.0-preview"] {
            let value: serde_json::Value = client
                .get(&menu_url)
                .query(&[("client_version", older)])
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(value["fixture_version"], "0.171.0");
        }
        let _ = client
            .post(format!("http://{address}/v1/responses"))
            .header("user-agent", "codex-tui/0.172.0")
            .json(&json!({"model": "common", "input": "synthetic"}))
            .send()
            .await
            .unwrap();
        let raised = relay.launch_catalog(&f.id, false, false).await.unwrap();
        assert_eq!(raised.raw()["fixture_version"], "0.172.0");
        core.abort();
        let _ = core.await;
        drop(relay);
        let restarted = make_relay();
        let fresh = restarted.launch_catalog(&f.id, false, false).await.unwrap();
        assert_eq!(fresh.client_version(), Some("0.172.0"));
        assert_eq!(fresh.raw()["fixture_version"], "0.172.0");
        upstream.abort();
        let _ = upstream.await;
    }

    async fn warm_issue_catalog(f: &Fixture, id: &str, models: &[&str]) {
        f.reply(
            StatusCode::OK,
            json!({"models": models.iter()
            .map(|model| json!({"slug":model})).collect::<Vec<_>>()}),
        );
        f.relay.launch_catalog(id, true, false).await.unwrap();
    }

    async fn model_admission_fixture(cooling: bool) -> (Fixture, crate::bindings::LaunchInfo) {
        let f = Fixture::new().await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        let reply = f
            .relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await
            .unwrap();
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&reply))
            .unwrap();
        let info = f
            .relay
            .bindings
            .launch_info(&pin.metadata().binding_anchor_key, chrono::Utc::now())
            .unwrap();
        assert!(info.managed);
        assert_eq!(info.current_model.as_deref(), Some("common"));
        if cooling {
            let now = chrono::Utc::now();
            let reset = now + chrono::Duration::hours(4);
            f.relay
                .store
                .update_metadata(&f.id, |account| {
                    account.health = crate::accounts::Health::Cooling {
                        reason: crate::accounts::HealthReason::Quota,
                        until: reset,
                        scope: "account".into(),
                    };
                    account.quota_cooling = Some(crate::accounts::QuotaCooling {
                        window: "5h".into(),
                        reset_at: reset,
                        started_at: now,
                    });
                })
                .unwrap();
        }
        (f, info)
    }

    #[tokio::test]
    async fn r13_g_current_model_recovery_precedes_stalled_source_catalog() {
        for requested in [None, Some("common")] {
            let (f, info) = model_admission_fixture(true).await;
            let refresh = CatalogRefreshOwner::new(
                f.relay
                    .catalogs
                    .begin_refresh(&f.id, RefreshMode::Force)
                    .unwrap()
                    .unwrap(),
                &f.relay.catalog_changed,
            );
            let requests = f.upstream.state.requests().len();
            let admitted = tokio::time::timeout(
                Duration::from_secs(2),
                f.relay.admit_data_model(
                    &info,
                    requested,
                    tokio::time::Instant::now() + Duration::from_secs(10),
                ),
            )
            .await
            .expect("current-model recovery must not await the stalled source catalog");
            assert_eq!(admitted.unwrap().as_deref(), Some("common"));
            assert!(f.relay.catalogs.view(&f.id).unwrap().refreshing);
            assert_eq!(f.upstream.state.requests().len(), requests);
            assert_eq!(
                f.relay
                    .bindings
                    .current(Some(&info.canonical_key))
                    .as_deref(),
                Some(f.id.as_str())
            );
            assert!(
                !f.relay
                    .dispatch_data_allowed(Some(&info.canonical_key), &f.id, Some("common"))
                    .await
            );
            drop(refresh);
        }
    }

    #[tokio::test]
    async fn r13_g_new_model_and_usable_source_still_require_catalog_admission() {
        for cooling in [false, true] {
            let (f, info) = model_admission_fixture(cooling).await;
            let requested = if cooling { "special" } else { "common" };
            let supported = if cooling { "common" } else { "special" };
            let refresh = CatalogRefreshOwner::new(
                f.relay
                    .catalogs
                    .begin_refresh(&f.id, RefreshMode::Force)
                    .unwrap()
                    .unwrap(),
                &f.relay.catalog_changed,
            );
            let admission = f.relay.admit_data_model(
                &info,
                Some(requested),
                tokio::time::Instant::now() + Duration::from_secs(10),
            );
            tokio::pin!(admission);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut admission)
                    .await
                    .is_err(),
                "new models and usable sources must await their catalog"
            );
            // Both the singleflight result and the forced unsupported-model
            // re-observation refuse this pick.
            let catalog = json!({"models":[{"slug":supported}]});
            f.reply(StatusCode::OK, catalog.clone());
            refresh.finish(Ok(catalog)).unwrap();
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(2), &mut admission)
                    .await
                    .unwrap(),
                Err(DataLaunchError::UnsupportedModel)
            ));
            let current = f
                .relay
                .bindings
                .launch_info(&info.canonical_key, chrono::Utc::now())
                .unwrap();
            assert_eq!(current.account, f.id);
            assert_eq!(current.current_model.as_deref(), Some("common"));
        }
    }

    /// A restarted core has no catalog in memory. Draining keeps the account's
    /// own conversations, so they must still be admitted after the restart.
    #[tokio::test]
    async fn draining_account_serves_its_own_conversations_after_a_restart() {
        let (f, info) = model_admission_fixture(false).await;
        // The conversation has been answered on this account.
        f.relay
            .bindings
            .begin_request(Some(&info.canonical_key), &f.id)
            .dispatched();
        f.relay
            .store
            .update_metadata(&f.id, |a| a.drain = true)
            .unwrap();
        f.relay.catalogs.remove(&f.id).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        // A new placement never reads a draining account's catalog.
        let requests = f.upstream.state.requests().len();
        assert!(f.relay.launch_catalog(&f.id, false, false).await.is_err());
        assert_eq!(f.upstream.state.requests().len(), requests);
        f.relay.catalogs.remove(&f.id).unwrap();
        f.reply(StatusCode::OK, json!({"models":[{"slug":"common"}]}));
        assert_eq!(
            f.relay
                .admit_data_model(&info, None, deadline)
                .await
                .expect("a draining owner must keep serving its conversation")
                .as_deref(),
            Some("common")
        );
        assert_eq!(f.upstream.state.requests().len(), requests + 1);
        assert_eq!(
            f.relay
                .bindings
                .current(Some(&info.canonical_key))
                .as_deref(),
            Some(f.id.as_str())
        );
        // Pause and disable still stop the read, drained or not.
        for state in [UserState::Paused, UserState::Disabled] {
            f.relay
                .store
                .update_metadata(&f.id, |a| a.user_state = state)
                .unwrap();
            f.relay.catalogs.remove(&f.id).unwrap();
            assert!(f.relay.launch_catalog(&f.id, false, true).await.is_err());
        }
        assert_eq!(f.upstream.state.requests().len(), requests + 1);
    }

    async fn second_issue_account(f: &Fixture) -> String {
        let mut second = credential(0);
        second["email"] = json!("second@example.invalid");
        second["account_id"] = json!("second-account");
        fs::write(
            f.cpa.join("second.json"),
            serde_json::to_vec(&second).unwrap(),
        )
        .unwrap();
        crate::platform::seed_account_fixtures(
            &f.relay.store,
            &f.cpa,
            &["codex:second@example.invalid".into()],
            false,
        )
        .unwrap();
        f.relay
            .store
            .list()
            .unwrap()
            .into_iter()
            .find(|a| a.email == "second@example.invalid")
            .unwrap()
            .id
    }

    fn quota_hold(
        account: &mut Account,
        model: Option<&str>,
        reset: chrono::DateTime<chrono::Utc>,
    ) {
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until: reset,
            scope: model.map_or_else(|| "account".into(), |m| format!("model:{m}")),
        };
        account.quota_cooling = Some(crate::accounts::QuotaCooling {
            window: "5h".into(),
            reset_at: reset,
            started_at: chrono::Utc::now(),
        });
    }

    #[tokio::test]
    async fn r30_launch_fetches_cooling_entitled_account_and_reports_its_recovery() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        let reset = chrono::Utc::now() + chrono::Duration::hours(4);
        f.relay
            .store
            .update_metadata(&second, |a| quota_hold(a, Some("special"), reset))
            .unwrap();
        // The cooling account has no cached catalog: issuance must fetch it.
        f.reply(StatusCode::OK, json!({"models":[{"slug":"special"}]}));
        let error = f
            .relay
            .issue_launch(issue_request(Some("special")), 10200)
            .await
            .err()
            .expect("cooling entitled model must fail issuance");
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.code(), "launch_unavailable");
        match error {
            LaunchError::ModelLimited {
                retry_after,
                earliest_account,
                reset_at,
            } => {
                assert_eq!(earliest_account, second);
                assert_eq!(reset_at, reset);
                assert!((14390..=14400).contains(&retry_after));
            }
            other => panic!("expected entitled model limit, got {other:?}"),
        }
        let requests = f.upstream.state.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].headers["chatgpt-account-id"], "second-account");
        assert!(f.relay.bindings.current(None).is_none());
    }

    #[tokio::test]
    async fn r30_limited_recovery_excludes_unentitled_and_other_model_holds() {
        let f = Fixture::new().await;
        let mut entitled = f.relay.store.load(&f.id).unwrap();
        let mut other = entitled.clone();
        other.id = "other".into();
        let now = chrono::Utc::now();
        let reset = now + chrono::Duration::hours(4);
        quota_hold(&mut entitled, Some("special"), reset);
        quota_hold(&mut other, None, now + chrono::Duration::minutes(1));
        let mut rows = vec![
            crate::bindings::Candidate {
                account: entitled,
                quota: None,
                inflight: 0,
            },
            crate::bindings::Candidate {
                account: other,
                quota: None,
                inflight: 0,
            },
        ];
        let entitlements = BTreeMap::from([(f.id.clone(), BTreeSet::from(["special".into()]))]);
        assert!(
            matches!(model_limited_launch(&f.relay.accounts, &rows, &entitlements, None, Some("special")),
            Some(LaunchError::ModelLimited { reset_at, .. }) if reset_at == reset)
        );
        // An applicable hold is required; a different model cannot block this one.
        quota_hold(&mut rows[0].account, Some("different"), reset);
        assert!(
            model_limited_launch(
                &f.relay.accounts,
                &rows,
                &entitlements,
                None,
                Some("special")
            )
            .is_none()
        );
        assert!(
            model_limited_launch(
                &f.relay.accounts,
                &rows,
                &entitlements,
                None,
                Some("absent")
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn r30_managed_new_model_admits_entitled_destination_and_excludes_healthy_source() {
        let (f, info) = model_admission_fixture(false).await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &second, &["common", "special"]).await;
        // The source's forced re-observation confirms that it lacks the pick.
        f.reply(StatusCode::OK, json!({"models":[{"slug":"common"}]}));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        assert_eq!(
            f.relay
                .admit_data_model(&info, Some("special"), deadline)
                .await
                .unwrap()
                .as_deref(),
            Some("special")
        );
        let candidates = f
            .relay
            .candidates(
                Provider::Codex,
                Some(&info.canonical_key),
                Some("special"),
                &BTreeSet::new(),
            )
            .await
            .unwrap();
        let managed = http_data::ManagedHttp {
            info: info.clone(),
            model: "special".into(),
        };
        let (candidates, coverage) = f
            .relay
            .launch_candidates(&managed, candidates, &BTreeSet::new(), deadline)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].account.id, second);
        assert!(coverage.unwrap().contains(&second));
        // Admission is side metadata; selection owns the actual guarded move.
        assert_eq!(
            f.relay.bindings.current(Some(&info.canonical_key)),
            Some(f.id.clone())
        );
        assert_eq!(
            f.relay
                .bindings
                .launch_info(&info.canonical_key, chrono::Utc::now())
                .unwrap()
                .current_model
                .as_deref(),
            Some("special")
        );
    }

    #[tokio::test]
    async fn r30_managed_failover_keeps_cooling_entitled_destinations_for_limit_selection() {
        let (f, info) = model_admission_fixture(false).await;
        let second = second_issue_account(&f).await;
        // Apply holds after adding all accounts: the Linux synthetic seeder
        // rebuilds both files, whereas Windows import preserves old health.
        let reset = chrono::Utc::now() + chrono::Duration::hours(2);
        f.relay
            .store
            .update_metadata(&f.id, |a| {
                quota_hold(a, None, reset + chrono::Duration::hours(2))
            })
            .unwrap();
        f.relay
            .store
            .update_metadata(&second, |a| quota_hold(a, Some("common"), reset))
            .unwrap();
        assert!(!f.relay.store.load(&f.id).unwrap().eligible(Some("common")));
        assert!(
            !f.relay
                .store
                .load(&second)
                .unwrap()
                .eligible(Some("common"))
        );
        assert!(
            f.relay
                .catalogs
                .view(&second)
                .unwrap()
                .observation
                .last_known()
                .is_none()
        );
        let requests_before = f.upstream.state.requests().len();
        f.reply(StatusCode::OK, json!({"models":[{"slug":"common"}]}));
        let candidates = f
            .relay
            .candidates(
                Provider::Codex,
                Some(&info.canonical_key),
                Some("common"),
                &BTreeSet::new(),
            )
            .await
            .unwrap();
        let managed = http_data::ManagedHttp {
            info,
            model: "common".into(),
        };
        let (candidates, _) = f
            .relay
            .launch_candidates(
                &managed,
                candidates,
                &BTreeSet::new(),
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
            .await
            .unwrap();
        let requests = f.upstream.state.requests();
        assert_eq!(requests.len(), requests_before + 1);
        assert_eq!(
            requests.last().unwrap().headers["chatgpt-account-id"],
            "second-account"
        );
        assert!(candidates.iter().any(|c| c.account.id == second));
        assert!(
            !candidates
                .iter()
                .find(|c| c.account.id == second)
                .unwrap()
                .account
                .eligible(Some("common"))
        );
    }

    #[tokio::test]
    async fn r30_catalog_assignment_excludes_paused_drain_disabled_relogin_and_free() {
        let f = Fixture::new().await;
        let mut account = f.relay.store.load(&f.id).unwrap();
        quota_hold(
            &mut account,
            None,
            chrono::Utc::now() + chrono::Duration::hours(1),
        );
        assert!(catalog_assignable(&account));
        for state in [UserState::Paused, UserState::Disabled] {
            account.user_state = state;
            assert!(!catalog_assignable(&account));
        }
        account.user_state = UserState::Active;
        account.drain = true;
        assert!(!catalog_assignable(&account));
        account.drain = false;
        account.health = Health::NeedsRelogin {
            reason: "test".into(),
            since: chrono::Utc::now(),
        };
        assert!(!catalog_assignable(&account));
        account.health = Health::Ready;
        account.provider = Provider::Claude;
        account.plan = Some("free".into());
        assert!(!catalog_assignable(&account));
        account.plan = Some("max".into());
        assert!(catalog_assignable(&account));
    }

    #[test]
    fn issue_launch_preference_rejects_ambiguity_including_id_label_collisions() {
        for (input, rows) in [
            ("same", vec![("a", "same"), ("b", "same")]),
            ("a", vec![("a", "first"), ("b", "a")]),
            ("missing", vec![("a", "first")]),
        ] {
            assert!(matches!(
                resolve_issue_preference(Some(input), rows.into_iter()),
                Err(LaunchError::Invalid)
            ));
        }
        assert_eq!(
            resolve_issue_preference(Some("a"), [("a", "a")].into_iter()).unwrap(),
            Some("a".into())
        );
    }

    #[tokio::test]
    async fn issue_launch_validates_before_any_catalog_request_or_placement() {
        let f = Fixture::new().await;
        for request in [
            issue_request(None),
            issue_request(Some("bad model")),
            LaunchRequest {
                resume_id: Some("../bad".into()),
                ..issue_request(Some("m"))
            },
            LaunchRequest {
                model_is_explicit: true,
                ..issue_request(None)
            },
        ] {
            assert!(matches!(
                f.relay.issue_launch(request, 10200).await,
                Err(LaunchError::Invalid)
            ));
        }
        assert!(matches!(
            f.relay.issue_launch(issue_request(Some("m")), 0).await,
            Err(LaunchError::Invalid)
        ));
        assert!(f.upstream.state.requests().is_empty());
    }

    #[test]
    fn n5c_launch_urgent_wire_is_optional_bool_and_rejects_unknown_authority() {
        let plain: LaunchRequest = serde_json::from_value(json!({"model":"common"})).unwrap();
        assert!(!plain.urgent);
        let urgent: LaunchRequest =
            serde_json::from_value(json!({"model":"common","urgent":true})).unwrap();
        assert!(urgent.urgent);
        for value in [
            json!(null),
            json!("move"),
            json!(1),
            json!({"session_id":"synthetic"}),
        ] {
            assert!(
                serde_json::from_value::<LaunchRequest>(json!({"model":"common","urgent":value}))
                    .is_err()
            );
        }
        assert!(
            serde_json::from_value::<LaunchRequest>(json!({
                "model":"common", "urgent":true, "policy_id":"synthetic-display-label",
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn n5c_urgent_launch_prepublication_and_plain_resume_preserve_overlay() {
        let f = Fixture::new().await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        let first = f
            .relay
            .issue_launch(
                LaunchRequest {
                    urgent: true,
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let anchor = pin.metadata().binding_anchor_key;
        assert_eq!(
            f.relay
                .bindings
                .routing_plan(Some(&anchor))
                .settings
                .on_5h_limit,
            crate::routing::On5hLimit::Move
        );
        let id = "12345678-1234-4234-8234-123456789abc";
        let key = format!("codex:{id}");
        f.relay
            .bindings
            .resolve_launch(Some(&anchor), Some(&key), chrono::Utc::now())
            .unwrap();
        for expected in [
            crate::routing::On5hLimit::Move,
            crate::routing::On5hLimit::Wait,
        ] {
            f.relay
                .bindings
                .set_routing_session_urgent(&crate::routing::session_id(&key), expected)
                .unwrap();
            let resumed = f
                .relay
                .issue_launch(
                    LaunchRequest {
                        resume_id: Some(id.into()),
                        ..issue_request(Some("common"))
                    },
                    10200,
                )
                .await
                .unwrap();
            assert_eq!(resumed.account, first.account);
            assert_eq!(
                f.relay
                    .bindings
                    .routing_plan(Some(&key))
                    .settings
                    .on_5h_limit,
                expected
            );
        }
        f.relay
            .bindings
            .set_routing_session(
                &crate::routing::session_id(&key),
                Some(crate::routing::Settings {
                    mode: crate::routing::Mode::Strict,
                    reset_wait_secs: 17,
                    on_5h_limit: crate::routing::On5hLimit::Wait,
                }),
                None,
                false,
            )
            .unwrap();
        f.relay
            .issue_launch(
                LaunchRequest {
                    urgent: true,
                    resume_id: Some(id.into()),
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        let plan = f.relay.bindings.routing_plan(Some(&key));
        assert_eq!(plan.settings.mode, crate::routing::Mode::Strict);
        assert_eq!(plan.settings.reset_wait_secs, 17);
        assert_eq!(plan.settings.on_5h_limit, crate::routing::On5hLimit::Move);
        assert_eq!(plan.anchor.as_deref(), Some(first.account.as_str()));
    }

    #[tokio::test]
    async fn issue_launch_selects_effective_model_and_never_pins_incompatible_preference() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        warm_issue_catalog(&f, &second, &["common", "special"]).await;
        let reply = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(f.id.clone()),
                    ..issue_request(Some("special"))
                },
                10200,
            )
            .await
            .unwrap();
        assert_eq!(reply.account, second);
        assert_eq!(reply.model.as_deref(), Some("special"));
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&reply))
            .unwrap();
        let metadata = pin.metadata();
        assert!(metadata.binding_anchor_key.starts_with("launch:"));
        assert!(!metadata.binding_anchor_key.contains(issued_handle(&reply)));
        assert!(metadata.advertised_models.is_empty());
        let info = f
            .relay
            .bindings
            .launch_info(&metadata.binding_anchor_key, chrono::Utc::now())
            .unwrap();
        assert_eq!(info.account, reply.account);
        assert!(reply.catalog_url.ends_with("/v1/models"));
        let another = f
            .relay
            .issue_launch(issue_request(Some("special")), 10200)
            .await
            .unwrap();
        assert!(issued_handle(&reply) != issued_handle(&another));
        let another_pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&another))
            .unwrap();
        assert_ne!(
            metadata.binding_anchor_key,
            another_pin.metadata().binding_anchor_key
        );
    }

    #[tokio::test]
    async fn issue_launch_resume_preserves_canonical_account_and_implicit_current_model() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        warm_issue_catalog(&f, &second, &["common", "special"]).await;
        let first = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(f.id.clone()),
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let anchor = pin.metadata().binding_anchor_key;
        f.relay
            .bindings
            .resolve_launch(Some(&anchor), Some("codex:resume-test"), chrono::Utc::now())
            .unwrap();
        let resumed = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(second),
                    resume_id: Some("resume-test".into()),
                    ..issue_request(Some("special"))
                },
                10200,
            )
            .await
            .unwrap();
        assert_eq!(resumed.account, f.id);
        assert_eq!(resumed.model.as_deref(), Some("common"));
        let resumed_pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&resumed))
            .unwrap();
        assert_eq!(
            f.relay
                .bindings
                .launch_info(
                    &resumed_pin.metadata().binding_anchor_key,
                    chrono::Utc::now()
                )
                .unwrap()
                .canonical_key,
            "codex:resume-test"
        );
    }

    #[tokio::test]
    async fn launch_refusal_reports_reserve_and_login_without_either_secret() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        let now = chrono::Utc::now();
        f.relay
            .store
            .update_metadata(&f.id, |a| {
                a.reserve_7d = 70;
                a.label = "sensitive-label".into();
            })
            .unwrap();
        f.relay
            .store
            .update_metadata(&second, |a| {
                a.health = crate::accounts::Health::NeedsRelogin {
                    reason: "sensitive-token".into(),
                    since: now,
                }
            })
            .unwrap();
        f.relay.observability.observe_poll(&f.id, json!({
            "observed_at":now,"source":"poll","windows":[
                {"name":"secondary","used_pct":30,"observed_at":now,"reset_at":now+chrono::Duration::days(4)}
            ]
        }),true).unwrap();
        let op = crate::issue_operation::IssueOperation::new(
            tokio::time::Instant::now() + ISSUE_CATALOG_BUDGET,
        );
        let result = f
            .relay
            .issue_launch_for_operation(issue_request(Some("common")), 10200, op.clone())
            .await;
        assert!(matches!(result, Err(LaunchError::Unavailable)));
        let report = op.report().clone().unwrap();
        let wire = serde_json::to_vec(
            &json!({"error":{"code":"launch_unavailable","diagnostics":report}}),
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&wire).contains("sensitive"));
        let message = crate::launch_diagnostics::admin_message(&wire).unwrap();
        for piece in [
            f.id.as_str(),
            second.as_str(),
            "gate=reserve",
            "gate=needs_relogin",
            "70%",
            "7d",
        ] {
            assert!(message.contains(piece), "{piece} missing in {message}");
        }
    }

    #[tokio::test]
    async fn codex_reset_save_and_clear_reach_the_next_placement_without_restart() {
        let f = Fixture::new().await;
        let initial = f.relay.live_settings(None).unwrap();
        let reset = chrono::Utc::now().timestamp() + 3600;
        let other = reset + 7200;
        for at in [reset, 0] {
            let current = f.relay.live_settings(None).unwrap();
            let patch = serde_json::from_value(
                json!({"revision":current.revision,"codex_reset_at":at,"claude_reset_at":other}),
            )
            .unwrap();
            let saved = f.relay.live_settings(Some(&patch)).unwrap();
            let runtime = saved.runtime.unwrap();
            assert_eq!(runtime.codex_reset_at, Some(at));
            assert_eq!(runtime.claude_reset_at, Some(other));
            assert_eq!(
                f.relay.bindings.spread_threshold_snapshot().claude_reset_at,
                other
            );
            assert_eq!(f.relay.live_settings(None).unwrap().codex_reset_at, at);
            assert_eq!(
                f.relay.bindings.spread_threshold_snapshot().codex_reset_at,
                at
            );
            let stale =
                serde_json::from_value(json!({"revision":current.revision,"codex_reset_at":at}))
                    .unwrap();
            assert!(f.relay.live_settings(Some(&stale)).is_err());
            assert_eq!(saved.gate_weekly_pct, initial.gate_weekly_pct);
        }
        let current = f.relay.live_settings(None).unwrap();
        assert_eq!(current.claude_reset_at, other);
        let clear =
            serde_json::from_value(json!({"revision":current.revision,"claude_reset_at":0}))
                .unwrap();
        let saved = f.relay.live_settings(Some(&clear)).unwrap();
        assert_eq!(saved.codex_reset_at, 0);
        assert_eq!(saved.runtime.unwrap().claude_reset_at, Some(0));
    }

    #[tokio::test]
    async fn weekly_preference_save_updates_the_next_selection_snapshot() {
        let f = Fixture::new().await;
        let state = f.relay.live_settings(None).unwrap();
        let patch =
            serde_json::from_value(json!({"revision":state.revision,"gate_weekly_pct":82.5}))
                .unwrap();
        let saved = f.relay.live_settings(Some(&patch)).unwrap();
        assert_eq!(saved.runtime.unwrap().gate_weekly_pct, Some(82.5));
        assert_eq!(
            f.relay.bindings.spread_threshold_snapshot().weekly,
            (82.5, 98.0)
        );
        let stale =
            serde_json::from_value(json!({"revision":state.revision,"gate_weekly_pct":75.0}))
                .unwrap();
        assert!(f.relay.live_settings(Some(&stale)).is_err());
        assert_eq!(f.relay.live_settings(None).unwrap().gate_weekly_pct, 82.5);
        assert_eq!(f.relay.bindings.spread_threshold_snapshot().weekly.0, 82.5);
    }

    #[tokio::test]
    async fn weekly_preference_never_strands_a_launch_or_reserved_resume() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        for id in [&f.id, &second] {
            warm_issue_catalog(&f, id, &["common"]).await;
        }
        let first = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(f.id.clone()),
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        assert_eq!(first.account, f.id);
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let now = chrono::Utc::now();
        f.relay
            .bindings
            .resolve_launch(
                Some(&pin.metadata().binding_anchor_key),
                Some("codex:reserved-resume"),
                now,
            )
            .unwrap();
        drop(pin);
        for (id, used, floor) in [(&f.id, 30, 70), (&second, 96, 0)] {
            f.relay
                .store
                .update_metadata(id, |a| a.reserve_7d = floor)
                .unwrap();
            f.relay.observability.observe_poll(id, json!({
                "observed_at":now, "source":"poll", "windows":[
                    {"name":"primary","used_pct":12,"observed_at":now,"reset_at":now+chrono::Duration::hours(4)},
                    {"name":"secondary","used_pct":used,"observed_at":now,"reset_at":now+chrono::Duration::days(4)}
                ]
            }),true).unwrap();
        }
        let fresh = f
            .relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await
            .expect("last account at 96% must accept new launches");
        assert_eq!(fresh.account, second);
        let resumed = f
            .relay
            .issue_launch(
                LaunchRequest {
                    resume_id: Some("reserved-resume".into()),
                    ..issue_request(None)
                },
                10200,
            )
            .await
            .expect("a reserved owner must not strand an implicit resume");
        assert_eq!(resumed.account, second);
        assert_eq!(resumed.model.as_deref(), Some("common"));
    }

    /// D44 T11 (F3): a launch cannot wait for a reset, so a crossed reserve
    /// 30 s before its reset moves a resume instead of refusing it.
    #[tokio::test]
    async fn d44_resume_within_reserve_reset_window_moves() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        for id in [&f.id, &second] {
            warm_issue_catalog(&f, id, &["common"]).await;
        }
        let first = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(f.id.clone()),
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        assert_eq!(first.account, f.id);
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let now = chrono::Utc::now();
        f.relay
            .bindings
            .resolve_launch(
                Some(&pin.metadata().binding_anchor_key),
                Some("codex:d44-near-reset"),
                now,
            )
            .unwrap();
        drop(pin);
        for (id, used, floor, reset) in [
            (&f.id, 30, 70, now + chrono::Duration::seconds(30)),
            (&second, 50, 0, now + chrono::Duration::days(4)),
        ] {
            f.relay
                .store
                .update_metadata(id, |a| a.reserve_7d = floor)
                .unwrap();
            f.relay.observability.observe_poll(id, json!({
                "observed_at":now, "source":"poll", "windows":[
                    {"name":"primary","used_pct":12,"observed_at":now,"reset_at":now+chrono::Duration::hours(4)},
                    {"name":"secondary","used_pct":used,"observed_at":now,"reset_at":reset}
                ]
            }),true).unwrap();
        }
        let resumed = f
            .relay
            .issue_launch(
                LaunchRequest {
                    resume_id: Some("d44-near-reset".into()),
                    ..issue_request(None)
                },
                10200,
            )
            .await
            .expect("a near-reset reserve must not refuse a resume (not PolicyBlocked)");
        assert_eq!(resumed.account, second);
    }

    /// D44 T12 (F5), settled by D45: the only owner keeps a 70% weekly reserve
    /// and its last reading is 2 h old (20% used). Launch has no usage
    /// pre-poll; the conversation reopens on its owner, and its first request
    /// refreshes the reading under the ordinary request rules.
    #[tokio::test]
    async fn f5_resume_with_stale_reserve_owner_and_no_alternative() {
        let f = Fixture::with_usage_fake().await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        let first = f
            .relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await
            .unwrap();
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let now = chrono::Utc::now();
        f.relay
            .bindings
            .resolve_launch(
                Some(&pin.metadata().binding_anchor_key),
                Some("codex:f5-stale-owner"),
                now,
            )
            .unwrap();
        drop(pin);
        f.relay
            .store
            .update_metadata(&f.id, |a| a.reserve_7d = 70)
            .unwrap();
        let at = now - chrono::Duration::hours(2);
        f.relay.observability.observe_poll(&f.id, json!({
            "observed_at":at, "source":"poll", "windows":[
                {"name":"primary","used_pct":12,"observed_at":at,"reset_at":now+chrono::Duration::hours(4)},
                {"name":"secondary","used_pct":20,"observed_at":at,"reset_at":now+chrono::Duration::days(4)}
            ]
        }),true).unwrap();
        let before = f.upstream.state.requests().len();
        let resumed = f
            .relay
            .issue_launch(
                LaunchRequest {
                    resume_id: Some("f5-stale-owner".into()),
                    ..issue_request(None)
                },
                10200,
            )
            .await;
        let polls = f.upstream.state.requests().len() - before;
        let resumed = resumed.unwrap_or_else(|error| {
            panic!("F5: resume refused ({error:?}) after {polls} upstream calls")
        });
        assert_eq!(resumed.account, f.id);
        assert_eq!(polls, 0, "launch reads no usage");
    }

    #[tokio::test]
    async fn r13_g_resume_refreshes_cached_destination_menu_without_source_catalog_or_flags() {
        for move_for_model in [false, true] {
            let f = Fixture::new().await;
            let second = second_issue_account(&f).await;
            warm_issue_catalog(&f, &f.id, &["common"]).await;
            warm_issue_catalog(&f, &second, &["common"]).await;
            let first = f
                .relay
                .issue_launch(
                    LaunchRequest {
                        account_pref: Some(f.id.clone()),
                        ..issue_request(Some("common"))
                    },
                    10200,
                )
                .await
                .unwrap();
            let pin = f
                .relay
                .launch_tokens
                .get_or_pin(issued_handle(&first))
                .unwrap();
            f.relay
                .bindings
                .resolve_launch(
                    Some(&pin.metadata().binding_anchor_key),
                    Some("codex:r13-g-model-resume"),
                    chrono::Utc::now(),
                )
                .unwrap();
            let now = chrono::Utc::now();
            f.relay
                .store
                .update_metadata(&f.id, |account| {
                    account.health = crate::accounts::Health::Cooling {
                        reason: crate::accounts::HealthReason::Quota,
                        until: now + chrono::Duration::hours(4),
                        scope: "account".into(),
                    };
                })
                .unwrap();
            f.relay.catalogs.remove(&f.id).unwrap();
            let before = f.upstream.state.requests().len();
            // The ready destination now serves the explicit model, although
            // its previously cached menu did not list it.
            f.reply(
                StatusCode::OK,
                json!({"models":[{"slug":"common"},{"slug":"special"}]}),
            );
            let resumed = f
                .relay
                .issue_launch(
                    LaunchRequest {
                        resume_id: Some("r13-g-model-resume".into()),
                        model_is_explicit: true,
                        move_for_model,
                        ..issue_request(Some("special"))
                    },
                    10200,
                )
                .await
                .unwrap();
            assert_eq!(resumed.account, second);
            assert_eq!(resumed.model.as_deref(), Some("special"));
            let calls = f.upstream.state.requests();
            assert_eq!(
                calls.len(),
                before + 1,
                "only destination menu is refreshed"
            );
            let destination = f.relay.store.load(&second).unwrap();
            let tokens = f.relay.store.tokens(&destination).unwrap();
            assert_eq!(
                calls[before].headers["authorization"],
                format!("Bearer {}", tokens.access_token)
            );
            assert!(calls[before].path_and_query.starts_with("/models"));
        }
    }

    #[tokio::test]
    async fn r13_g_model_scoped_current_limit_recovers_explicit_and_implicit_resume() {
        for explicit in [true, false] {
            let f = Fixture::new().await;
            let second = second_issue_account(&f).await;
            warm_issue_catalog(&f, &f.id, &["common"]).await;
            warm_issue_catalog(&f, &second, &["common"]).await;
            let first = f
                .relay
                .issue_launch(
                    LaunchRequest {
                        account_pref: Some(f.id.clone()),
                        ..issue_request(Some("common"))
                    },
                    10200,
                )
                .await
                .unwrap();
            let pin = f
                .relay
                .launch_tokens
                .get_or_pin(issued_handle(&first))
                .unwrap();
            f.relay
                .bindings
                .resolve_launch(
                    Some(&pin.metadata().binding_anchor_key),
                    Some("codex:r13-g-scoped-resume"),
                    chrono::Utc::now(),
                )
                .unwrap();
            f.relay
                .store
                .update_metadata(&f.id, |account| {
                    account.health = crate::accounts::Health::Cooling {
                        reason: crate::accounts::HealthReason::Quota,
                        until: chrono::Utc::now() + chrono::Duration::hours(4),
                        scope: "model:common".into(),
                    };
                })
                .unwrap();
            f.relay.catalogs.remove(&f.id).unwrap();
            let before = f.upstream.state.requests().len();
            let resumed = f
                .relay
                .issue_launch(
                    LaunchRequest {
                        resume_id: Some("r13-g-scoped-resume".into()),
                        model_is_explicit: explicit,
                        ..issue_request(explicit.then_some("common"))
                    },
                    10200,
                )
                .await
                .unwrap();
            assert_eq!(resumed.account, second);
            assert_eq!(resumed.model.as_deref(), Some("common"));
            assert_eq!(
                f.upstream.state.requests().len(),
                before,
                "a current-model limit cannot fetch the unusable source catalog"
            );
        }
    }

    #[tokio::test]
    async fn issue_launch_explicit_resume_requires_consent_and_strict_move_is_durable() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        warm_issue_catalog(&f, &second, &["common", "special"]).await;
        let first = f
            .relay
            .issue_launch(
                LaunchRequest {
                    account_pref: Some(f.id.clone()),
                    ..issue_request(Some("common"))
                },
                10200,
            )
            .await
            .unwrap();
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let anchor = pin.metadata().binding_anchor_key;
        f.relay
            .bindings
            .resolve_launch(
                Some(&anchor),
                Some("codex:strict-resume"),
                chrono::Utc::now(),
            )
            .unwrap();
        f.relay
            .bindings
            .policies
            .set_session(
                &crate::routing::session_id(&anchor),
                Some(crate::routing::Settings {
                    mode: crate::routing::Mode::Strict,
                    reset_wait_secs: 7,
                    on_5h_limit: crate::routing::On5hLimit::Wait,
                }),
                None,
                Some(&f.id),
            )
            .unwrap();
        let denied = f
            .relay
            .issue_launch(
                LaunchRequest {
                    resume_id: Some("strict-resume".into()),
                    model_is_explicit: true,
                    ..issue_request(Some("special"))
                },
                10200,
            )
            .await;
        assert!(matches!(denied, Err(LaunchError::ConsentRequired)));
        assert_eq!(
            f.relay
                .bindings
                .launch_info("codex:strict-resume", chrono::Utc::now())
                .unwrap()
                .account,
            f.id
        );
        let moved = f
            .relay
            .issue_launch(
                LaunchRequest {
                    resume_id: Some("strict-resume".into()),
                    model_is_explicit: true,
                    move_for_model: true,
                    ..issue_request(Some("special"))
                },
                10200,
            )
            .await
            .unwrap();
        assert_eq!(moved.account, second);
        let plan = f.relay.bindings.routing_plan(Some("codex:strict-resume"));
        assert_eq!(plan.settings.mode, crate::routing::Mode::Strict);
        assert_eq!(plan.anchor.as_deref(), Some(second.as_str()));
        // An undelivered token is disposable; already durable history is not.
        // Exercise cleanup after a completed authorization without inventing
        // a reversible policy transaction or transport-failure injection API.
        let durable_path = f.relay.store.home().join("state/routing-policies.json");
        let durable = fs::read(&durable_path).unwrap();
        drop(PendingIssue::new(f.relay.launch_tokens.clone(), "launch:late-error").unwrap());
        assert_eq!(fs::read(&durable_path).unwrap(), durable);
        let restarted = crate::routing::PolicyStore::new(
            f.relay.store.home(),
            crate::routing::Settings::default(),
        )
        .unwrap();
        assert_eq!(
            restarted.plan(Some(&anchor)).anchor.as_deref(),
            Some(second.as_str())
        );
    }

    #[tokio::test]
    async fn issue_launch_token_capacity_precedes_binding_mutation() {
        let f = Fixture::new().await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        for i in 0..crate::launch_tokens::CAPACITY {
            f.relay
                .launch_tokens
                .issue(crate::launch_tokens::LaunchMetadata {
                    binding_anchor_key: format!("launch:capacity-{i}"),
                    advertised_models: BTreeSet::new(),
                })
                .unwrap();
        }
        let before = f.relay.bindings.export().unwrap();
        assert!(matches!(
            f.relay
                .issue_launch(issue_request(Some("common")), 10200)
                .await,
            Err(LaunchError::Capacity)
        ));
        assert_eq!(f.relay.bindings.export().unwrap(), before);
    }

    fn scoped_pending_fixture() -> (
        tempfile::TempDir,
        crate::boxes::BoxRegistry,
        crate::boxes::BoxScope,
    ) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/tests/box-pending-issue");
        std::fs::create_dir_all(&root).unwrap();
        let home = qb_testkit::fixture::home_in(root).unwrap();
        let boxes = crate::boxes::BoxRegistry::open(home.path()).unwrap();
        let (scope, _key) = boxes
            .add(crate::boxes::BoxName::parse("sample-box").unwrap())
            .unwrap()
            .into_parts();
        (home, boxes, scope)
    }

    #[test]
    fn scoped_pending_pins_exact_scope_and_removes_unpublished_token() {
        let (_home, _boxes, scope) = scoped_pending_fixture();
        let tokens = crate::launch_tokens::LaunchTokenRegistry::default();
        let pending =
            PendingIssue::new_scoped(tokens.clone(), "launch:sample", scope.clone()).unwrap();
        let key = zeroize::Zeroizing::new(pending.token.expose_secret().to_owned());
        assert!(tokens.get_or_pin_scoped(&key, Some(&scope)).is_ok());
        assert!(matches!(
            tokens.get_or_pin(&key),
            Err(crate::launch_tokens::LaunchTokenError::ScopeMismatch)
        ));
        drop(pending);
        assert!(matches!(
            tokens.get_or_pin_scoped(&key, Some(&scope)),
            Err(crate::launch_tokens::LaunchTokenError::Missing)
        ));
    }

    #[test]
    fn scoped_pending_refuses_revoke_and_caller_drop_before_publication() {
        for revoked in [false, true] {
            let (_home, boxes, scope) = scoped_pending_fixture();
            let tokens = crate::launch_tokens::LaunchTokenRegistry::default();
            let mut pending =
                PendingIssue::new_scoped(tokens.clone(), "launch:sample", scope.clone()).unwrap();
            let key = zeroize::Zeroizing::new(pending.token.expose_secret().to_owned());
            let operation = crate::issue_operation::IssueOperation::new(
                tokio::time::Instant::now() + Duration::from_secs(60),
            );
            let caller = operation.caller_guard();
            if revoked {
                boxes.revoke(scope.name()).unwrap();
            } else {
                drop(caller);
            }
            assert!(matches!(
                pending.publish_scoped(&boxes, &operation),
                Err(LaunchError::Unavailable)
            ));
            assert!(!pending.published);
            drop(pending);
            assert!(matches!(
                tokens.get_or_pin_scoped(&key, Some(&scope)),
                Err(crate::launch_tokens::LaunchTokenError::Missing)
            ));
        }
    }

    #[test]
    fn scoped_pending_publication_preserves_token_scope_and_refuses_unscoped() {
        let (_home, boxes, scope) = scoped_pending_fixture();
        let tokens = crate::launch_tokens::LaunchTokenRegistry::default();
        let operation = crate::issue_operation::IssueOperation::new(
            tokio::time::Instant::now() + Duration::from_secs(60),
        );
        let _caller = operation.caller_guard();
        let mut pending =
            PendingIssue::new_scoped(tokens.clone(), "launch:sample", scope.clone()).unwrap();
        let key = zeroize::Zeroizing::new(pending.token.expose_secret().to_owned());
        pending.publish_scoped(&boxes, &operation).unwrap();
        assert!(pending.published);
        drop(pending);
        assert!(tokens.get_or_pin_scoped(&key, Some(&scope)).is_ok());
        assert!(matches!(
            tokens.get_or_pin(&key),
            Err(crate::launch_tokens::LaunchTokenError::ScopeMismatch)
        ));
        let mut ordinary = PendingIssue::new(tokens, "launch:ordinary").unwrap();
        assert!(matches!(
            ordinary.publish_scoped(&boxes, &operation),
            Err(LaunchError::Unavailable)
        ));
        assert!(!ordinary.published);
    }

    #[test]
    fn issue_launch_unpublished_token_rolls_back_on_error_and_unwind() {
        let registry = crate::launch_tokens::LaunchTokenRegistry::default();
        let pending = PendingIssue::new(registry.clone(), "launch:rollback").unwrap();
        let handle = pending.token.expose_secret().to_owned();
        drop(pending);
        assert!(matches!(
            registry.get_or_pin(&handle),
            Err(crate::launch_tokens::LaunchTokenError::Missing)
        ));
        let pending = PendingIssue::new(registry.clone(), "launch:unwind").unwrap();
        let handle = pending.token.expose_secret().to_owned();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _pending = pending;
                panic!("synthetic issuance failure");
            }))
            .is_err()
        );
        assert!(registry.get_or_pin(&handle).is_err());
        let mut pending = PendingIssue::new(registry.clone(), "launch:published").unwrap();
        let handle = pending.token.expose_secret().to_owned();
        pending.published = true;
        drop(pending);
        assert!(registry.get_or_pin(&handle).is_ok());
    }

    #[tokio::test]
    async fn issue_launch_failed_strict_writer_preserves_binding_and_anchor_and_frees_token() {
        let f = Fixture::new().await;
        let second = second_issue_account(&f).await;
        warm_issue_catalog(&f, &f.id, &["common"]).await;
        warm_issue_catalog(&f, &second, &["special"]).await;
        let first = f
            .relay
            .issue_launch(issue_request(Some("common")), 10200)
            .await
            .unwrap();
        let pin = f
            .relay
            .launch_tokens
            .get_or_pin(issued_handle(&first))
            .unwrap();
        let anchor = pin.metadata().binding_anchor_key;
        f.relay
            .bindings
            .resolve_launch(
                Some(&anchor),
                Some("codex:frozen-resume"),
                chrono::Utc::now(),
            )
            .unwrap();
        f.relay
            .bindings
            .policies
            .set_session(
                &crate::routing::session_id(&anchor),
                Some(crate::routing::Settings {
                    mode: crate::routing::Mode::Strict,
                    reset_wait_secs: 7,
                    on_5h_limit: crate::routing::On5hLimit::Wait,
                }),
                None,
                Some(&f.id),
            )
            .unwrap();
        f.relay.bindings.policies.freeze();
        assert!(matches!(
            f.relay
                .issue_launch(
                    LaunchRequest {
                        resume_id: Some("frozen-resume".into()),
                        model_is_explicit: true,
                        move_for_model: true,
                        ..issue_request(Some("special"))
                    },
                    10200
                )
                .await,
            Err(LaunchError::Unavailable)
        ));
        assert_eq!(
            f.relay
                .bindings
                .launch_info("codex:frozen-resume", chrono::Utc::now())
                .unwrap()
                .account,
            f.id
        );
        assert_eq!(
            f.relay
                .bindings
                .routing_plan(Some("codex:frozen-resume"))
                .anchor
                .as_deref(),
            Some(f.id.as_str())
        );
        // Exactly the delivered first handle remains; the failed attempt must
        // not consume a hidden slot. This also tests callback-error RAII cleanup.
        for i in 1..crate::launch_tokens::CAPACITY {
            f.relay
                .launch_tokens
                .issue(crate::launch_tokens::LaunchMetadata {
                    binding_anchor_key: format!("launch:after-failure-{i}"),
                    advertised_models: BTreeSet::new(),
                })
                .unwrap();
        }
    }

    #[test]
    fn issue_launch_error_mapping_keeps_capacity_distinct_and_store_failures_closed() {
        use crate::bindings::LaunchError as B;
        use crate::launch_tokens::LaunchTokenError as T;
        assert!(matches!(
            issue_token_error(T::Capacity),
            LaunchError::Capacity
        ));
        assert!(matches!(issue_token_error(T::Entropy), LaunchError::Store));
        assert!(matches!(
            issue_binding_error(B::Capacity),
            LaunchError::Capacity
        ));
        assert!(matches!(
            issue_binding_error(B::ConsentRequired),
            LaunchError::ConsentRequired
        ));
        for error in [
            B::Busy,
            B::PolicyBlocked,
            B::EntitlementsUnknown,
            B::BindingChanged,
        ] {
            assert!(matches!(
                issue_binding_error(error),
                LaunchError::Unavailable
            ));
        }
    }

    #[tokio::test]
    async fn issue_launch_unknown_catalog_is_not_an_empty_entitlement_or_a_placement() {
        let f = Fixture::new().await;
        f.reply(StatusCode::BAD_GATEWAY, json!({"error":"synthetic"}));
        let before = f.relay.bindings.export().unwrap();
        assert!(matches!(
            f.relay
                .issue_launch(issue_request(Some("common")), 10200)
                .await,
            Err(LaunchError::Unavailable)
        ));
        assert_eq!(f.relay.bindings.export().unwrap(), before);
        assert_eq!(f.upstream.state.requests().len(), 1);
        assert!(
            f.upstream.state.requests()[0]
                .path_and_query
                .starts_with("/models")
        );
    }
}

impl std::fmt::Debug for LaunchIngress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LaunchIngress([REDACTED])")
    }
}

/// Forward frames unchanged, including trailers. Header delivery does not end
/// launch activity: only EOF/cancellation drops this body's lifetime pin.
struct LaunchBody {
    inner: axum::body::Body,
    pin: Option<Arc<crate::launch_tokens::LaunchPin>>,
}

impl hyper::body::Body for LaunchBody {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        let result = hyper::body::Body::poll_frame(std::pin::Pin::new(&mut self.inner), cx);
        if matches!(&result, std::task::Poll::Ready(None | Some(Err(_)))) {
            self.pin.take();
        }
        result
    }
    fn is_end_stream(&self) -> bool {
        hyper::body::Body::is_end_stream(&self.inner)
    }
    fn size_hint(&self) -> hyper::body::SizeHint {
        hyper::body::Body::size_hint(&self.inner)
    }
}

pub(super) fn pin_body(
    mut response: Response,
    pin: Option<Arc<crate::launch_tokens::LaunchPin>>,
) -> Response {
    if let Some(pin) = pin {
        let inner = std::mem::replace(response.body_mut(), axum::body::Body::empty());
        *response.body_mut() = axum::body::Body::new(LaunchBody {
            inner,
            pin: Some(pin),
        });
    }
    response
}

/// Only the ticket owner constructs this. A waiter owns only `Notified`.
struct CatalogRefreshOwner<'a> {
    guard: Option<crate::catalog::RefreshGuard>,
    changed: &'a tokio::sync::Notify,
}

impl<'a> CatalogRefreshOwner<'a> {
    fn new(guard: crate::catalog::RefreshGuard, changed: &'a tokio::sync::Notify) -> Self {
        Self {
            guard: Some(guard),
            changed,
        }
    }

    #[cfg(test)]
    fn finish(
        self,
        reply: Result<serde_json::Value, crate::catalog::RefreshFailure>,
    ) -> Result<(), crate::catalog::CatalogError> {
        self.finish_with_client_version(reply, None)
    }

    fn finish_with_client_version(
        mut self,
        reply: Result<serde_json::Value, crate::catalog::RefreshFailure>,
        client_version: Option<String>,
    ) -> Result<(), crate::catalog::CatalogError> {
        // finish consumes the guard and releases its cache lock before self Drop.
        self.guard
            .take()
            .expect("refresh owner")
            .finish_with_client_version(reply, client_version)
    }
}

impl Drop for CatalogRefreshOwner<'_> {
    fn drop(&mut self) {
        // Cancellation/unwind must clear the ticket before waking its waiters.
        drop(self.guard.take());
        self.changed.notify_waiters();
    }
}

#[cfg(test)]
mod operation_catalog_owner_tests {
    use super::*;
    use crate::catalog::{CatalogCache, Observation};
    use std::future::Future;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct ObserveWake {
        cache: CatalogCache,
        woke: AtomicBool,
        saw_refreshing: AtomicBool,
    }

    impl std::task::Wake for ObserveWake {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.saw_refreshing
                .store(self.cache.view("a").unwrap().refreshing, Ordering::SeqCst);
            self.woke.store(true, Ordering::SeqCst);
        }
    }

    fn ready<F: Future>(mut future: std::pin::Pin<&mut F>) -> bool {
        let waker = std::task::Waker::noop();
        future
            .as_mut()
            .poll(&mut std::task::Context::from_waker(waker))
            .is_ready()
    }

    #[tokio::test]
    async fn owner_drop_clears_ticket_before_notifying_registered_waiter() {
        let cache = CatalogCache::default();
        let changed = tokio::sync::Notify::new();
        let owner = CatalogRefreshOwner::new(
            cache
                .begin_refresh("a", RefreshMode::Force)
                .unwrap()
                .unwrap(),
            &changed,
        );
        let notified = changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable(); // same ordering as launch_catalog
        let observer = Arc::new(ObserveWake {
            cache: cache.clone(),
            woke: AtomicBool::new(false),
            saw_refreshing: AtomicBool::new(true),
        });
        let waker = std::task::Waker::from(observer.clone());
        assert!(
            notified
                .as_mut()
                .poll(&mut std::task::Context::from_waker(&waker))
                .is_pending()
        );
        assert!(cache.view("a").unwrap().refreshing);
        drop(owner);
        assert!(observer.woke.load(Ordering::SeqCst));
        assert!(!observer.saw_refreshing.load(Ordering::SeqCst));
        assert!(ready(notified.as_mut()));
        let view = cache.view("a").unwrap();
        assert!(!view.refreshing);
        assert!(matches!(
            view.observation,
            Observation::RefreshFailed {
                reason: RefreshFailure::Cancelled,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn waiter_drop_does_not_cancel_owners_ticket_or_notify() {
        let cache = CatalogCache::default();
        let changed = tokio::sync::Notify::new();
        let owner = CatalogRefreshOwner::new(
            cache
                .begin_refresh("a", RefreshMode::Force)
                .unwrap()
                .unwrap(),
            &changed,
        );
        let mut waiter = Box::pin(changed.notified());
        waiter.as_mut().enable();
        assert!(!ready(waiter.as_mut()));
        drop(waiter);
        assert!(cache.view("a").unwrap().refreshing);
        assert!(matches!(
            cache.begin_refresh("a", RefreshMode::Force),
            Err(CatalogError::RefreshInFlight)
        ));
        drop(owner);
        assert!(!cache.view("a").unwrap().refreshing);
    }

    #[tokio::test]
    async fn finish_error_and_unwind_both_clear_then_notify() {
        for mode in 0..3 {
            let cache = CatalogCache::default();
            let changed = tokio::sync::Notify::new();
            let owner = CatalogRefreshOwner::new(
                cache
                    .begin_refresh("a", RefreshMode::Force)
                    .unwrap()
                    .unwrap(),
                &changed,
            );
            let notified = changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if mode == 0 {
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        let _owner = owner;
                        panic!("synthetic owner unwind");
                    }))
                    .is_err()
                );
            } else if mode == 1 {
                owner.finish(Err(RefreshFailure::Transport)).unwrap();
            } else {
                owner.finish(Ok(serde_json::json!({"models":[]}))).unwrap();
            }
            assert!(ready(notified.as_mut()));
            assert!(!cache.view("a").unwrap().refreshing);
            if mode == 2 {
                assert!(matches!(
                    cache.view("a").unwrap().observation,
                    Observation::Known(_)
                ));
            }
        }
    }

    struct OutputOwner {
        pending: Option<PendingIssue>,
        dropped: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl Drop for OutputOwner {
        fn drop(&mut self) {
            drop(self.pending.take());
            let _ = self.dropped.take().unwrap().send(());
        }
    }

    #[tokio::test]
    async fn cancellation_during_admitted_blocking_work_keeps_token_with_task() {
        let registry = crate::launch_tokens::LaunchTokenRegistry::default();
        let operation = crate::issue_operation::IssueOperation::new(
            tokio::time::Instant::now() + Duration::from_secs(3600),
        );
        let (entered, entered_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let (dropped, dropped_rx) = tokio::sync::oneshot::channel();
        let task_registry = registry.clone();
        let task_operation = operation.clone();
        let mut caller = Box::pin(async move {
            let _caller = task_operation.caller_guard();
            crate::boxes::spawn_blocking(move || {
                let pending = PendingIssue::new(task_registry, "launch:operation-pin").unwrap();
                task_operation.admit().unwrap();
                entered
                    .send(pending.token.expose_secret().to_owned())
                    .unwrap();
                release_rx.recv().unwrap();
                assert!(task_operation.check().is_ok());
                OutputOwner {
                    pending: Some(pending),
                    dropped: Some(dropped),
                }
            })
            .await
            .unwrap()
        });
        assert!(!ready(caller.as_mut()));
        let handle = entered_rx.await.unwrap();
        drop(caller);
        assert!(operation.check().is_ok()); // admission already won
        drop(registry.get_or_pin(&handle).unwrap());
        release.send(()).unwrap();
        dropped_rx.await.unwrap();
        assert!(registry.get_or_pin(&handle).is_err());
    }

    #[tokio::test]
    async fn ready_unconsumed_blocking_output_discards_unpublished_token() {
        let registry = crate::launch_tokens::LaunchTokenRegistry::default();
        let pending = PendingIssue::new(registry.clone(), "launch:operation-ready").unwrap();
        let handle = pending.token.expose_secret().to_owned();
        let (dropped, dropped_rx) = tokio::sync::oneshot::channel();
        let join = crate::boxes::spawn_blocking(move || OutputOwner {
            pending: Some(pending),
            dropped: Some(dropped),
        });
        while !join.is_finished() {
            tokio::task::yield_now().await;
        }
        drop(join); // never poll the ready JoinHandle's output
        dropped_rx.await.unwrap();
        assert!(registry.get_or_pin(&handle).is_err());
    }
}

impl RelayState {
    /// D22 issuance only. The authenticated caller supplies the actual data port
    /// and the launcher-resolved effective model; no config is read here.
    pub async fn issue_launch(
        &self,
        request: LaunchRequest,
        data_port: u16,
    ) -> Result<LaunchReply, LaunchError> {
        // Direct/internal callers get the same guard; HTTP uses route entry.
        let operation = crate::issue_operation::IssueOperation::new(
            tokio::time::Instant::now() + ISSUE_CATALOG_BUDGET,
        );
        let _caller = operation.caller_guard();
        self.issue_launch_for_operation(request, data_port, operation)
            .await
    }

    pub(crate) async fn issue_launch_for_operation(
        &self,
        request: LaunchRequest,
        data_port: u16,
        operation: crate::issue_operation::IssueOperation,
    ) -> Result<LaunchReply, LaunchError> {
        self.issue_launch_scoped_for_operation(request, data_port, operation, None)
            .await
    }

    /// Host-admin registration resolves the actual grant before entering this
    /// path. No label or caller-supplied socket address can construct a scope.
    pub(crate) async fn issue_box_launch_for_operation(
        &self,
        request: LaunchRequest,
        data_port: u16,
        operation: crate::issue_operation::IssueOperation,
        registry: crate::boxes::BoxRegistry,
        authority: crate::boxes::BoxAuthority,
    ) -> Result<LaunchReply, LaunchError> {
        let admitted = authority.admit().map_err(|_| LaunchError::Unavailable)?;
        crate::boxes::scope_request(
            admitted,
            self.issue_launch_scoped_for_operation(
                request,
                data_port,
                operation,
                Some((registry, authority)),
            ),
        )
        .await
    }

    async fn issue_launch_scoped_for_operation(
        &self,
        request: LaunchRequest,
        data_port: u16,
        operation: crate::issue_operation::IssueOperation,
        box_authority: Option<(crate::boxes::BoxRegistry, crate::boxes::BoxAuthority)>,
    ) -> Result<LaunchReply, LaunchError> {
        // Guard also makes direct cancellation of this future observable.
        let caller = operation.caller_guard();
        let result = tokio::time::timeout_at(
            operation.deadline(),
            self.issue_launch_with_preference(request, data_port, operation.clone(), box_authority),
        )
        .await
        .map_err(|_| LaunchError::Unavailable)?;
        caller.disarm();
        result
    }

    async fn issue_launch_with_preference(
        &self,
        request: LaunchRequest,
        data_port: u16,
        operation: crate::issue_operation::IssueOperation,
        box_authority: Option<(crate::boxes::BoxRegistry, crate::boxes::BoxAuthority)>,
    ) -> Result<LaunchReply, LaunchError> {
        operation.check().map_err(|_| LaunchError::Unavailable)?;
        use crate::launch_diagnostics::{Cause, Report};
        validate_issue_request(&request, data_port)?;
        if self.is_draining() {
            operation.failure(Cause::Draining);
            return Err(LaunchError::Unavailable);
        }
        let resume_key = request.resume_id.as_ref().map(|id| format!("codex:{id}"));
        // launch_info understands canonical aliases; current() alone does not.
        // This is a metadata observation, never adoption or placement.
        let prior_table = self.bindings.clone();
        let prior_key = resume_key.clone();
        let prior_operation = operation.clone();
        let prior = crate::boxes::spawn_blocking(move || {
            prior_operation
                .check()
                .map_err(|_| LaunchError::Unavailable)?;
            Ok::<_, LaunchError>(
                prior_key
                    .as_deref()
                    .and_then(|key| prior_table.launch_info(key, chrono::Utc::now()).ok()),
            )
        })
        .await
        .map_err(|_| LaunchError::Store)??;
        operation.check().map_err(|_| LaunchError::Unavailable)?;
        if request.model.is_none()
            && prior
                .as_ref()
                .and_then(|info| info.current_model.as_ref())
                .is_none()
        {
            return Err(LaunchError::Invalid);
        }
        let store = self.store.clone();
        let list_operation = operation.clone();
        let accounts = crate::boxes::spawn_blocking(move || {
            list_operation
                .check()
                .map_err(|_| LaunchError::Unavailable)?;
            store.list().map_err(|_| LaunchError::Store)
        })
        .await
        .map_err(|_| LaunchError::Store)??;
        operation.check().map_err(|_| LaunchError::Unavailable)?;
        let preference = resolve_issue_preference(
            request.account_pref.as_deref(),
            accounts
                .iter()
                .filter(|a| a.provider == Provider::Codex)
                .map(|a| (a.id.as_str(), a.label.as_str())),
        )?;
        let prior_model = prior.as_ref().and_then(|p| p.current_model.clone());
        // Match placement: an implicit resume retains its proved current model.
        let effective = if prior.is_some() && !request.model_is_explicit {
            prior_model.or_else(|| request.model.clone())
        } else {
            request.model.clone().or(prior_model)
        };
        let bound = prior.as_ref().map(|p| p.account.as_str());
        let (mut candidates, initial, _, _, _, excluded) = self
            .candidates_with_evidence(
                Provider::Codex,
                resume_key.as_deref(),
                None,
                &BTreeSet::new(),
            )
            .await
            .map_err(|_| LaunchError::Store)?;
        let initial_report = Report::observe(
            &self.accounts,
            &initial,
            &excluded,
            effective.as_deref(),
            None,
            bound,
        );
        *operation.report() = Some(initial_report);
        drop(initial);
        // Fetch without any binding/policy/registry lock. Unknown != empty.
        // Stale evidence is allowed only for the already bound account.
        let mut ids: BTreeSet<String> = candidates
            .iter()
            .filter(|c| catalog_assignable(&c.account))
            .map(|c| c.account.id.clone())
            .collect();
        let bound_usable = prior.as_ref().is_some_and(|info| {
            candidates.iter().any(|candidate| {
                candidate.account.id == info.account
                    && candidate.account.eligible(info.current_model.as_deref())
                    && candidate
                        .account
                        .reserve_eligible_at(candidate.quota.as_ref(), chrono::Utc::now())
            })
        });
        if let Some(info) = prior.as_ref().filter(|_| !bound_usable) {
            ids.remove(&info.account);
        }
        if let Some(info) = prior.as_ref().filter(|_| bound_usable) {
            ids.insert(info.account.clone());
        }
        // One shared budget includes every queued catalog, not eight seconds
        // per wave. Fail the whole issuance before placement on exhaustion.
        let deadline = operation.deadline();
        let explicit_model = request
            .model
            .as_deref()
            .filter(|_| request.model_is_explicit);
        let refresh_missing_catalog = prior.is_some() && !bound_usable;
        let entitlements: crate::bindings::LaunchEntitlements = collect_issue_catalogs(
            ids,
            prior
                .as_ref()
                .filter(|_| bound_usable)
                .map(|info| info.account.as_str()),
            deadline,
            |id, existing| async move {
                let wanted = explicit_model.filter(|_| refresh_missing_catalog);
                self.issue_menu(&id, existing, wanted).await
            },
        )
        .await?
        .into_iter()
        .collect();
        // D45: when only a limit blocks the bound owner, the conversation may
        // reopen on it. The owner stays out of `entitlements`, so selection of a
        // destination is unchanged; its menu is requested only without one.
        let limited_owner = prior.as_ref().filter(|info| {
            !bound_usable
                && candidates.iter().any(|c| {
                    c.account.id == info.account
                        && c.account.only_quota_can_block(
                            effective.as_deref(),
                            self.bindings
                                .existing_placement(Some(&info.canonical_key), &info.account),
                            chrono::Utc::now(),
                        )
                })
        });
        let owner_menu = if let Some(info) = limited_owner {
            let pinned = self
                .bindings
                .routing_plan(Some(&info.canonical_key))
                .settings
                .mode
                == crate::routing::Mode::Strict;
            let destination = !pinned
                && candidates.iter().any(|c| {
                    c.account.id != info.account
                        && entitlements.get(&c.account.id).is_some_and(|menu| {
                            effective.as_ref().is_none_or(|model| menu.contains(model))
                        })
                        && self
                            .bindings
                            .account_dispatch_eligible(c, effective.as_deref())
                });
            // Keep half of what is left for placement and the reply.
            let now = tokio::time::Instant::now();
            let fetch_until =
                (!destination).then(|| now + deadline.saturating_duration_since(now) / 2);
            self.limited_owner_menu(&info.account, explicit_model, fetch_until)
                .await
        } else {
            None
        };
        // Without any menu, the model this conversation already runs on is
        // still the owner's; it can explain a limit but not reopen anything.
        let limited_owner = limited_owner
            .filter(|info| match (&owner_menu, effective.as_ref()) {
                (Some(menu), Some(model)) => menu.contains(model),
                (None, Some(model)) => info.current_model.as_ref() == Some(model),
                (_, None) => false,
            })
            .map(|info| info.account.clone());
        let (refreshed, sources, observed, store_evidence, runtime_evidence, excluded) = self
            .candidates_with_evidence(
                Provider::Codex,
                resume_key.as_deref(),
                None,
                &BTreeSet::new(),
            )
            .await
            .map_err(|_| LaunchError::Store)?;
        let report = Report::observe(
            &self.accounts,
            &sources,
            &excluded,
            effective.as_deref(),
            Some(&entitlements),
            bound,
        );
        *operation.report() = Some(report);
        candidates = refreshed;
        // A usable account whose menu could not be read. Its failure, not the
        // owner's limit, is what a retry can fix.
        let unverified = prior.as_ref().is_some_and(|info| {
            candidates.iter().any(|c| {
                c.account.id != info.account
                    && catalog_assignable(&c.account)
                    && !entitlements.contains_key(&c.account.id)
                    && self
                        .bindings
                        .account_dispatch_eligible(c, effective.as_deref())
            })
        });
        // Even a model-less selection must have a known catalog. Keep the bound
        // account for authoritative resume handling, never silently force it away.
        candidates.retain(|c| {
            entitlements.contains_key(&c.account.id)
                || prior
                    .as_ref()
                    .is_some_and(|info| info.account == c.account.id)
        });
        let table = self.bindings.clone();
        let registry = self.launch_tokens.clone();
        let obs = self.observability.clone();
        if self.is_draining() {
            return Err(LaunchError::Unavailable);
        }
        operation.check().map_err(|_| LaunchError::Unavailable)?;
        let task_operation = operation.clone();
        let runtime = self.accounts.clone();
        let store = self.store.clone();
        let admission_model = effective;
        let limited = model_limited_launch(
            &self.accounts,
            &candidates,
            &entitlements,
            limited_owner.as_deref(),
            admission_model.as_deref(),
        );
        let box_scope = box_authority
            .as_ref()
            .map(|(_, authority)| authority.scope().clone());
        let (reply, mut pending) =
            crate::boxes::spawn_blocking(move || -> Result<_, LaunchError> {
                runtime
                    .with_selection_admission_models(&table, Provider::Codex, |eligible| {
                        let operation = task_operation;
                        operation.check().map_err(|_| LaunchError::Unavailable)?;
                        // Preserve the original's current denial for model/consent
                        // classification. The transaction is already held; load()
                        // would reacquire it. Final selected-account admission below
                        // prevents this classification row authorizing dispatch.
                        if let Some(info) = &prior {
                            let candidate = candidates
                                .iter_mut()
                                .find(|candidate| candidate.account.id == info.account)
                                .ok_or(LaunchError::Unavailable)?;
                            candidate.account = store
                                .read_account_unlocked(&info.account)
                                .map_err(|_| LaunchError::Store)?;
                            candidate.account.expire_health(chrono::Utc::now());
                        }
                        candidates.retain(|candidate| {
                            let keep = prior
                                .as_ref()
                                .is_some_and(|info| info.account == candidate.account.id)
                                || eligible(
                                    &candidate.account.id,
                                    false,
                                    admission_model.as_deref(),
                                );
                            if !keep && let Some(report) = operation.report().as_mut() {
                                report.reject(&candidate.account.id, "admission");
                            }
                            keep
                        });
                        // Bound model/account changes while awaiting catalogs require a retry.
                        // Placement itself still re-resolves canonical identity under its gate.
                        let current = resume_key
                            .as_deref()
                            .and_then(|key| table.launch_info(key, chrono::Utc::now()).ok());
                        if current != prior {
                            operation.failure(Cause::Changed);
                            return Err(LaunchError::Unavailable);
                        }
                        operation.check().map_err(|_| LaunchError::Unavailable)?;
                        let anchor = issue_anchor()?;
                        // Allocate before durable policy/binding mutation. Empty means no
                        // menu advertised yet; /models owns acceptance and metadata recording.
                        if !crate::boxes::dispatch_allowed() {
                            return Err(LaunchError::Unavailable);
                        }
                        let pending = match box_scope {
                            Some(scope) => PendingIssue::new_scoped(registry, &anchor, scope)?,
                            None => PendingIssue::new(registry, &anchor)?,
                        };
                        let check = |id: &str, existing: bool, model: Option<&str>| {
                            // D45 dispatches nothing: the owner's fresh row, read
                            // above in this transaction, must show only a limit.
                            let reopens = || {
                                !store.writes_stopped()
                                    && (owner_menu.is_some() || entitlements.contains_key(id))
                                    && prior.as_ref().is_some_and(|info| info.account == id)
                                    && candidates.iter().any(|c| {
                                        c.account.id == id
                                            && c.account.only_quota_can_block(
                                                model,
                                                existing,
                                                chrono::Utc::now(),
                                            )
                                    })
                            };
                            let allowed = eligible(id, existing, model) || reopens();
                            if !allowed {
                                operation.failure(Cause::Admission);
                                if let Some(report) = operation.report().as_mut() {
                                    report.reject(id, "admission");
                                }
                            }
                            allowed
                        };
                        let (placement, gates) =
                            crate::bindings::selection_diagnostics::capture(|| {
                                table.place_launch_for_issue_evidence(
                                    crate::bindings::LaunchRequest {
                                        anchor_key: &anchor,
                                        resume_key: resume_key.as_deref(),
                                        model: request.model.as_deref(),
                                        model_is_explicit: request.model_is_explicit,
                                        account_pref: preference.as_deref(),
                                        allow_move_for_model: request.move_for_model,
                                    },
                                    &candidates,
                                    &sources,
                                    crate::bindings::MoveObservations::same(observed),
                                    store_evidence,
                                    runtime_evidence,
                                    &entitlements,
                                    owner_menu.as_ref(),
                                    chrono::Utc::now(),
                                    Some(&operation),
                                    Some(&check),
                                    |policies, consent| {
                                        policies.authorize_model_move_for_issue(
                                            consent,
                                            Some(&operation),
                                        )
                                    },
                                )
                            });
                        let placement = placement.map_err(|error| {
                            use crate::bindings::LaunchError as B;
                            if let Some(report) = operation.report().as_mut() {
                                for (id, gate) in gates {
                                    report.reject(&id, gate);
                                }
                                match &error {
                                    B::Busy => report.fail(Cause::Busy),
                                    B::MoveGuard => report.fail(Cause::Guard),
                                    B::PolicyBlocked => report.fail(Cause::Policy),
                                    B::EntitlementsUnknown => report.fail(Cause::Catalog),
                                    B::NoEligibleAccount if unverified => {
                                        report.fail(Cause::Catalog);
                                    }
                                    B::BindingChanged => report.fail(Cause::Changed),
                                    B::UnknownLaunch => report.fail(Cause::Unknown),
                                    _ => {}
                                }
                            }
                            if matches!(error, crate::bindings::LaunchError::NoEligibleAccount)
                                && !unverified
                            {
                                limited
                                    .clone()
                                    .unwrap_or_else(|| issue_binding_error(error))
                            } else {
                                issue_binding_error(error)
                            }
                        })?;
                        if request.urgent {
                            table
                                .set_routing_session_urgent(
                                    &crate::routing::session_id(&placement.canonical_key),
                                    crate::routing::On5hLimit::Move,
                                )
                                .map_err(|_| LaunchError::Store)?;
                        }
                        for event in &placement.moves {
                            if event.is_placement {
                                obs.record_placement(event);
                            }
                            obs.record_group_move(
                                &event.key,
                                event.from.as_deref(),
                                &event.to,
                                &event.reason,
                                event.bytes,
                                event.keys,
                                event.debug_pin,
                            );
                            // Checkpoint ledger filters out model_choice/launch_model, but
                            // this event and record_group_move's panel update preserve why.
                            tracing::info!(account = %event.to, reason = %event.reason,
                    "launch account placement");
                        }
                        let base_url = format!(
                            "http://127.0.0.1:{data_port}/l/{}/v1",
                            pending.token.expose_secret()
                        );
                        pending.registry.bind_activity(&pending.token, &table);
                        let reply = LaunchReply {
                            catalog_url: format!("{base_url}/models"),
                            base_url,
                            account: placement.account,
                            model: placement.effective_model,
                        };
                        // Returning the guard keeps cancellation cleanup alive in the task
                        // output too. Never attempt to undo a durable policy/binding move.
                        Ok((reply, pending))
                    })
                    .map_err(|_| LaunchError::Store)?
            })
            .await
            .map_err(|_| LaunchError::Store)??;
        if !operation.can_reply() {
            return Err(LaunchError::Unavailable);
        }
        if let Some((registry, _)) = box_authority {
            pending.publish_scoped(&registry, &operation)?;
        } else {
            pending.published = true;
        }
        Ok(reply)
    }

    /// One account's menu for an issuance, without its currently denied models.
    async fn issue_menu(
        &self,
        id: &str,
        existing: bool,
        wanted: Option<&str>,
    ) -> Result<BTreeSet<String>, ()> {
        let mut catalog = self.launch_catalog(id, false, existing).await?;
        // A cached menu predating a new model is not a current denial.
        // Refresh only a missing explicit pick, inside the SAME issue
        // budget; this never bypasses destination admission or D30.
        if wanted.is_some_and(|model| {
            !catalog.supported().contains(model)
                && !self.catalogs.is_model_denied(id, model).unwrap_or(true)
        }) {
            catalog = self.launch_catalog(id, true, existing).await?;
        }
        Ok(self.permitted_models(id, &catalog))
    }

    fn permitted_models(&self, id: &str, catalog: &KnownCatalog) -> BTreeSet<String> {
        let mut supported = catalog.supported().clone();
        supported.retain(|model| !self.catalogs.is_model_denied(id, model).unwrap_or(true));
        supported
    }

    /// D45: the menu of a bound owner that only a limit blocks. Without
    /// `fetch_until` nothing is requested. Otherwise a failed or slow lookup
    /// leaves the last known menu, bounded like every existing launch's.
    async fn limited_owner_menu(
        &self,
        id: &str,
        wanted: Option<&str>,
        fetch_until: Option<tokio::time::Instant>,
    ) -> Option<BTreeSet<String>> {
        if let Some(deadline) = fetch_until
            && let Ok(Ok(menu)) =
                tokio::time::timeout_at(deadline, self.issue_menu(id, true, wanted)).await
        {
            return Some(menu);
        }
        let view = self.catalogs.view(id).ok()?;
        let known = view.observation.last_known()?;
        (known.observed_at().elapsed() < BOUND_STALE_LIMIT)
            .then(|| self.permitted_models(id, known))
    }

    /// Failed refreshes never manufacture an empty entitlement set. Existing
    /// launches may retain a bounded previous menu; new placements fail closed.
    pub(crate) async fn launch_catalog(
        &self,
        id: &str,
        force: bool,
        existing: bool,
    ) -> Result<Arc<KnownCatalog>, ()> {
        let deadline = tokio::time::Instant::now() + CATALOG_DEADLINE;
        let store = self.store.clone();
        let account_id = id.to_owned();
        let codex = crate::boxes::spawn_blocking(move || store.load(&account_id))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?
            .provider
            == Provider::Codex;
        let mut force = force;
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(());
            }
            let version = codex.then(|| self.codex_catalog_version.effective());
            let current = self.catalogs.view(id).map_err(|_| ())?;
            let matches_version = |catalog: &KnownCatalog| {
                version.is_none_or(|required| {
                    catalog
                        .client_version()
                        .and_then(super::catalog_client_version::Version::parse)
                        .is_some_and(|used| used >= required)
                })
            };
            let outdated = codex
                && !current
                    .observation
                    .last_known()
                    .is_some_and(|c| matches_version(c));
            let notified = self.catalog_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            match self.catalogs.begin_refresh(
                id,
                if force || outdated {
                    RefreshMode::Force
                } else {
                    RefreshMode::IfDue
                },
            ) {
                Ok(Some(guard)) => {
                    let owner = CatalogRefreshOwner::new(guard, &self.catalog_changed);
                    let result = tokio::time::timeout_at(
                        deadline,
                        self.fetch_launch_catalog(id, version, existing),
                    )
                    .await
                    .unwrap_or(Err(RefreshFailure::Transport));
                    let _ =
                        owner.finish_with_client_version(result, version.map(|v| v.to_string()));
                }
                Ok(None) => {}
                Err(CatalogError::RefreshInFlight) => {
                    tokio::time::timeout_at(deadline, notified)
                        .await
                        .map_err(|_| ())?;
                    force = false;
                    continue;
                }
                Err(_) => return Err(()),
            }
            // A concurrent version raise cannot make an older in-flight answer current.
            let required = codex.then(|| self.codex_catalog_version.effective());
            let observation = self.catalogs.view(id).map_err(|_| ())?.observation;
            let catalog = match observation {
                Observation::Known(catalog) => catalog,
                Observation::RefreshFailed {
                    previous: Some(catalog),
                    ..
                } if existing && catalog.observed_at().elapsed() < BOUND_STALE_LIMIT => catalog,
                _ => return Err(()),
            };
            let usable_version = required.is_none_or(|required| {
                catalog
                    .client_version()
                    .and_then(super::catalog_client_version::Version::parse)
                    .is_some_and(|used| used >= required)
            });
            if usable_version {
                return Ok(catalog);
            }
            if required == version {
                return Err(());
            }
            force = false;
        }
    }

    async fn fetch_launch_catalog(
        &self,
        id: &str,
        client_version: Option<super::catalog_client_version::Version>,
        existing: bool,
    ) -> Result<serde_json::Value, RefreshFailure> {
        let _slot = self
            .catalog_slots
            .acquire()
            .await
            .map_err(|_| RefreshFailure::Cancelled)?;
        if self.is_draining() {
            return Err(RefreshFailure::Cancelled);
        }
        // Excluded accounts do not even trigger credential refresh work.
        let store = self.store.clone();
        let account_id = id.to_owned();
        let before = crate::boxes::spawn_blocking(move || store.load(&account_id))
            .await
            .map_err(|_| RefreshFailure::Cancelled)?
            .map_err(|_| RefreshFailure::Unauthorized)?;
        if !catalog_fetchable(&before, existing) {
            return Err(RefreshFailure::Cancelled);
        }
        let (mut account, mut tokens) = self
            .tokens
            .before_request(
                self.store.clone(),
                self.observability.clone(),
                id.to_owned(),
            )
            .await
            .map_err(|_| RefreshFailure::Unauthorized)?;
        if !catalog_fetchable(&account, existing) {
            return Err(RefreshFailure::Cancelled);
        }
        let base = match account.provider {
            Provider::Codex => &self.codex_base,
            Provider::Claude => &self.anthropic_base,
        };
        #[cfg(any(test, all(feature = "testkit", debug_assertions)))]
        if !base.starts_with("http://127.0.0.1:") {
            return Err(RefreshFailure::Transport);
        }
        for attempt in 0..2 {
            if self.is_draining() {
                return Err(RefreshFailure::Cancelled);
            }
            if !catalog_fetchable(&account, existing) {
                return Err(RefreshFailure::Cancelled);
            }
            let mut source_headers = HeaderMap::new();
            if account.provider == Provider::Claude {
                source_headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            }
            let headers = super::headers::upstream(&source_headers, &account, &tokens.access_token)
                .map_err(|_| RefreshFailure::Unauthorized)?;
            let request = match account.provider {
                Provider::Codex => self.client.get(format!("{base}/models")).query(&[(
                    "client_version",
                    client_version.expect("Codex fetch version").to_string(),
                )]),
                Provider::Claude => self.client.get(format!("{base}/v1/models")),
            };
            let mut response = request
                .headers(headers)
                .header("accept", "application/json")
                .header(
                    "user-agent",
                    concat!("quota-baton/", env!("CARGO_PKG_VERSION")),
                )
                .timeout(CATALOG_DEADLINE)
                .send()
                .await
                .map_err(|_| RefreshFailure::Transport)?;
            let status = response.status();
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| RefreshFailure::Transport)?
            {
                if body.len().saturating_add(chunk.len()) > crate::catalog::MAX_RAW_BYTES {
                    return Err(RefreshFailure::InvalidCatalog(CatalogError::RawLimit));
                }
                body.extend_from_slice(&chunk);
            }
            if status == StatusCode::UNAUTHORIZED {
                if poll_requires_update(account.provider, status, response.headers(), &body) {
                    return Err(RefreshFailure::Upstream);
                }
                if !credentials::is_linked(&account)
                    && poll_revoked(account.provider, &body)
                    && self
                        .tokens
                        .is_current(self.store.clone(), &account, &tokens)
                        .await
                        .map_err(|_| RefreshFailure::Unauthorized)?
                {
                    self.tokens
                        .revoke_if_current(self.store.clone(), &account, &tokens)
                        .await
                        .map_err(|_| RefreshFailure::Unauthorized)?;
                    return Err(RefreshFailure::Unauthorized);
                }
                if attempt == 0 {
                    if let Some((updated, refreshed)) = self
                        .tokens
                        .after_401(
                            self.store.clone(),
                            self.observability.clone(),
                            account.clone(),
                            &tokens,
                        )
                        .await
                        .map_err(|_| RefreshFailure::Unauthorized)?
                    {
                        account = updated;
                        tokens = refreshed;
                        continue;
                    }
                    self.tokens
                        .cool_unavailable_auth(self.store.clone(), &account, &tokens)
                        .await
                        .map_err(|_| RefreshFailure::Unauthorized)?;
                } else {
                    self.tokens
                        .auth_failed(
                            self.store.clone(),
                            self.observability.clone(),
                            account,
                            &tokens,
                        )
                        .await
                        .map_err(|_| RefreshFailure::Unauthorized)?;
                }
                return Err(RefreshFailure::Unauthorized);
            }
            if !status.is_success() {
                return Err(RefreshFailure::Upstream);
            }
            return serde_json::from_slice(&body)
                .map_err(|_| RefreshFailure::InvalidCatalog(CatalogError::InvalidShape));
        }
        Err(RefreshFailure::Unauthorized)
    }

    pub fn start_catalog_scheduler(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let relay = self.clone();
        crate::boxes::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let codex_only = tokio::select! {
                    _ = relay.wait_for_drain() => return,
                    _ = tick.tick() => false,
                    _ = relay.catalog_version_changed.notified() => true,
                };
                let store = relay.store.clone();
                let Ok(Ok(accounts)) = crate::boxes::spawn_blocking(move || store.list()).await
                else {
                    continue;
                };
                for account in accounts.into_iter().filter(catalog_assignable) {
                    if codex_only && account.provider != Provider::Codex {
                        continue;
                    }
                    if relay.is_draining() {
                        return;
                    }
                    let _ = relay.launch_catalog(&account.id, false, true).await;
                }
            }
        })
    }
}

// Bounded resolver/model checks; endpoint callers own native protocol framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DataLaunchError {
    Relaunch,
    Invalid,
    Busy,
    UnsupportedModel,
    Unavailable,
    PolicyBlocked,
    Changed,
}

impl DataLaunchError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Relaunch => "launch_expired",
            Self::Invalid => "invalid_launch",
            Self::Busy => "launch_busy",
            Self::UnsupportedModel => "model_not_supported",
            Self::Unavailable => "launch_unavailable",
            Self::PolicyBlocked => "routing_policy_blocked",
            Self::Changed => "launch_binding_changed",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Relaunch => "실행 연결이 만료되었습니다. codex-qb를 다시 실행해 주세요.",
            Self::Invalid => "실행 연결의 대화 정보를 확인하지 못했습니다.",
            Self::Busy => {
                "이 대화에 진행 중인 요청이나 연결이 있습니다. 끝난 뒤 다시 실행해 주세요."
            }
            Self::UnsupportedModel => {
                "이 대화의 계정은 요청한 모델을 지원하지 않습니다. 모델을 바꾸거나 --move-for-model로 다시 실행해 주세요."
            }
            Self::Unavailable => {
                "계정의 모델 목록이나 연결을 확인하지 못했습니다. 잠시 후 다시 시도해 주세요."
            }
            Self::PolicyBlocked => "대화의 계정 사용 정책을 확인해 주세요.",
            Self::Changed => "대화의 계정이 변경되었습니다. codex-qb를 다시 실행해 주세요.",
        }
    }

    pub(super) fn status(self) -> StatusCode {
        match self {
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::CONFLICT,
        }
    }
}

fn data_binding_error(error: crate::bindings::LaunchError) -> DataLaunchError {
    use crate::bindings::LaunchError as E;
    match error {
        E::UnknownLaunch => DataLaunchError::Relaunch,
        E::InvalidMetadata | E::AnchorConflict => DataLaunchError::Invalid,
        E::Busy => DataLaunchError::Busy,
        E::ModelUnsupported | E::ConsentRequired => DataLaunchError::UnsupportedModel,
        E::PolicyBlocked => DataLaunchError::PolicyBlocked,
        E::BindingChanged => DataLaunchError::Changed,
        E::NoEligibleAccount | E::EntitlementsUnknown | E::Capacity | E::Retired | E::MoveGuard => {
            DataLaunchError::Unavailable
        }
    }
}

impl RelayState {
    /// Existing C8 binding authority is resolved before optional token authority.
    /// None denotes ordinary unbound legacy traffic, never scoped expiry.
    pub(super) async fn resolve_data_launch(
        &self,
        ingress: Option<&LaunchIngress>,
        request_key: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<Option<crate::bindings::LaunchInfo>, DataLaunchError> {
        if self.is_draining() {
            return Err(DataLaunchError::Unavailable);
        }
        let scoped = ingress.is_some();
        let anchor = ingress
            .and_then(|ingress| ingress.pin.as_ref())
            .map(|pin| pin.metadata().binding_anchor_key);
        let key = request_key.map(str::to_owned);
        let table = self.bindings.clone();
        let operation = crate::issue_operation::IssueOperation::new(deadline);
        let caller = operation.caller_guard();
        let task_operation = operation.clone();
        let resolved = tokio::time::timeout_at(
            deadline,
            crate::boxes::spawn_blocking(move || {
                table.resolve_launch_for_operation(
                    anchor.as_deref(),
                    key.as_deref(),
                    chrono::Utc::now(),
                    Some(&task_operation),
                )
            }),
        )
        .await
        .map_err(|_| DataLaunchError::Unavailable)?
        .map_err(|_| DataLaunchError::Unavailable)?;
        if !operation.can_reply() || self.is_draining() {
            return Err(DataLaunchError::Unavailable);
        }
        caller.disarm();
        match resolved {
            Ok(info) => Ok(Some(info)),
            Err(crate::bindings::LaunchError::UnknownLaunch) if !scoped => Ok(None),
            Err(error) => Err(data_binding_error(error)),
        }
    }

    /// Side metadata only. The original HTTP body / WS frame is never rewritten.
    /// Unknown catalogs do not authorize a model or imply an empty entitlement.
    pub(super) async fn admit_data_model(
        &self,
        info: &crate::bindings::LaunchInfo,
        requested_model: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<Option<String>, DataLaunchError> {
        if !info.managed {
            return Ok(requested_model.map(str::to_owned));
        }
        let model = requested_model
            .or(info.current_model.as_deref())
            .filter(|model| crate::catalog::valid_model_id(model))
            .map(str::to_owned)
            .ok_or(DataLaunchError::Invalid)?;
        // Resolve recovery before catalog I/O: an unusable source's refresh
        // can consume the entire WS upgrade deadline before selection runs.
        // Only its proved current model gets this exception; destination
        // entitlement and final dispatch checks remain mandatory.
        let recovering_current = info.current_model.as_deref() == Some(model.as_str())
            && !self
                .dispatch_data_allowed(Some(&info.canonical_key), &info.account, Some(&model))
                .await;
        let mut catalog = if recovering_current {
            None
        } else {
            let observed =
                tokio::time::timeout_at(deadline, self.launch_catalog(&info.account, false, true))
                    .await;
            match observed {
                Ok(Ok(catalog)) => Some(catalog),
                _ if info.current_model.as_deref() == Some(model.as_str())
                    && !self
                        .dispatch_data_allowed(
                            Some(&info.canonical_key),
                            &info.account,
                            Some(&model),
                        )
                        .await =>
                {
                    None
                }
                _ => return Err(DataLaunchError::Unavailable),
            }
        };
        // A proved current model can recover from an unusable source after
        // restart. Destination entitlement and policy gates still run before
        // dispatch; an unproved new pick never gets this exception.
        if let Some(catalog) = catalog.as_mut() {
            let denied = self
                .catalogs
                .is_model_denied(&info.account, &model)
                .map_err(|_| DataLaunchError::Unavailable)?;
            if !denied && !catalog.supported().contains(&model) {
                // Refresh a missing pick before looking for an entitled destination.
                if let Ok(Ok(updated)) = tokio::time::timeout_at(
                    deadline,
                    self.launch_catalog(&info.account, true, true),
                )
                .await
                {
                    *catalog = updated;
                }
            }
            if denied || !catalog.supported().contains(&model) {
                let candidates = self
                    .candidates(
                        Provider::Codex,
                        Some(&info.canonical_key),
                        None,
                        &BTreeSet::new(),
                    )
                    .await
                    .map_err(|_| DataLaunchError::Unavailable)?;
                let mut entitled = false;
                for candidate in candidates
                    .iter()
                    .filter(|c| c.account.id != info.account && catalog_assignable(&c.account))
                {
                    if self
                        .catalogs
                        .is_model_denied(&candidate.account.id, &model)
                        .map_err(|_| DataLaunchError::Unavailable)?
                    {
                        continue;
                    }
                    if let Ok(Ok(destination)) = tokio::time::timeout_at(
                        deadline,
                        self.launch_catalog(&candidate.account.id, false, false),
                    )
                    .await
                        && destination.supported().contains(&model)
                        && !self
                            .catalogs
                            .is_model_denied(&candidate.account.id, &model)
                            .map_err(|_| DataLaunchError::Unavailable)?
                    {
                        entitled = true;
                        break;
                    }
                }
                if !entitled {
                    return Err(DataLaunchError::UnsupportedModel);
                }
            }
        }
        if self.is_draining() {
            return Err(DataLaunchError::Unavailable);
        }
        let table = self.bindings.clone();
        let key = info.canonical_key.clone();
        let account = info.account.clone();
        let accepted_model = model.clone();
        let operation = crate::issue_operation::IssueOperation::new(deadline);
        let caller = operation.caller_guard();
        let task_operation = operation.clone();
        tokio::time::timeout_at(
            deadline,
            crate::boxes::spawn_blocking(move || {
                table.record_launch_model_for_operation(
                    &key,
                    &account,
                    &accepted_model,
                    chrono::Utc::now(),
                    Some(&task_operation),
                )
            }),
        )
        .await
        .map_err(|_| DataLaunchError::Unavailable)?
        .map_err(|_| DataLaunchError::Unavailable)?
        .map_err(data_binding_error)?;
        if !operation.can_reply() || self.is_draining() {
            return Err(DataLaunchError::Unavailable);
        }
        caller.disarm();
        Ok(Some(model))
    }
}
