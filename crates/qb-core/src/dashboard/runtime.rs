//! Shared memory observer. The existing Observability writer drives tick/archive.
use super::{history::*, *};
use crate::{accounts::Provider, bindings::BindingTable};
use axum::http::HeaderMap;
use chrono::{Local, Offset};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

struct State {
    model: Dashboard,
    activity: ActivityLog,
    usage: UsageHistory,
    usage_forecasts: crate::usage_forecast::Forecasts,
    forecast_revision: u64,
    forecast_members: Option<BTreeSet<String>>,
    accounts: BTreeMap<AccountId, AccountFacts>,
    credits: BTreeMap<AccountId, bool>,
    credit_releases: BTreeMap<AccountId, CreditRelease>,
    incomplete: BTreeSet<SessionId>,
    membership_generation: u64,
    routing_revision: Option<u64>,
    quota_waits: BTreeMap<u64, QuotaWaitEntry>,
    quota_wait_next: u64,
    quota_wait_complete: bool,
}
#[derive(Clone, PartialEq, Eq)]
struct AccountFacts {
    user: crate::accounts::UserState,
    drain: bool,
    credits: bool,
    credit_hold: bool,
    quota_cooling: Option<crate::accounts::QuotaCooling>,
}
// A paid release makes the account usable before the subscription renews.
// Keep the old window until a later observation actually confirms renewal.
struct CreditRelease {
    window: WindowName,
    at: DateTime<Utc>,
    due: DateTime<Utc>,
}

impl CreditRelease {
    fn track(pending: &mut BTreeMap<AccountId, Self>, event: &DiskActivityEvent) {
        let Some(id) = &event.account else { return };
        match event.kind {
            ActivityKind::AccountChanged if event.data.action == Some(SettingAction::CreditsOn) => {
                if let (Some(window), Some(due)) = (&event.data.window, event.data.reset_at)
                    && (pending.len() < 128 || pending.contains_key(id))
                {
                    pending.insert(
                        id.clone(),
                        Self {
                            window: window.clone(),
                            at: event.ts,
                            due,
                        },
                    );
                }
            }
            ActivityKind::QuotaReached | ActivityKind::QuotaReset => {
                pending.remove(id);
            }
            _ => {}
        }
    }

    fn renewed(&self, w: &WindowObservation, at: DateTime<Utc>) -> bool {
        w.scope == WindowScope::Account
            && self.window == w.name
            && at > self.at
            && w.used_pct.is_some_and(|pct| {
                pct == 0.0
                    || (pct < 100.0 && at >= self.due && w.reset_at.is_some_and(|next| next > at))
            })
    }
}

struct Lookup {
    id: SessionId,
    sid: String,
}
pub struct Runtime {
    state: Mutex<State>,
    bindings: Mutex<Weak<BindingTable>>,
    events: Mutex<Option<tokio::sync::broadcast::Sender<serde_json::Value>>>,
    started: Instant,
    last_tick: Mutex<Instant>,
    next: AtomicU64,
    frozen: AtomicBool,
    lookup_root: Mutex<Option<PathBuf>>,
    lookup_enabled: AtomicBool,
    lookups: Mutex<VecDeque<Lookup>>,
}
pub(crate) struct Archive {
    pub activity: Option<ActivityLog>,
    pub usage: Option<UsageHistory>,
}
const QUOTA_WAIT_CAP: usize = 4096;
struct QuotaWaitEntry {
    session: SessionId,
    account: AccountId,
    reset_at: DateTime<Utc>,
    deadline: Instant,
}
/// Visibility lifetime only: never owns a receipt, caller guard or binding lease.
pub(crate) struct QuotaWaitGuard {
    runtime: Weak<Runtime>,
    id: u64,
}
impl Drop for QuotaWaitGuard {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.upgrade() else {
            return;
        };
        if let Some(mut state) = runtime.writable()
            && let Some(wait) = state.quota_waits.remove(&self.id)
        {
            state.model.notify_changed(&wait.session);
        }
    }
}
pub struct RequestGuard {
    runtime: Arc<Runtime>,
    pub id: u64,
    session: SessionId,
    move_at: Option<DateTime<Utc>>,
}
pub struct SocketGuard {
    runtime: Arc<Runtime>,
    id: u64,
}
pub struct PacingGuard {
    runtime: Arc<Runtime>,
    request: u64,
}
#[derive(Clone)]
pub struct PacingSource {
    runtime: Arc<Runtime>,
    request: u64,
}
impl PacingSource {
    pub fn start(&self) -> PacingGuard {
        self.runtime.pace(self.request, Some(Utc::now()));
        PacingGuard {
            runtime: self.runtime.clone(),
            request: self.request,
        }
    }
}
impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Some(mut state) = self.runtime.writable() {
            state.model.socket_close(self.id);
        }
    }
}
impl Drop for PacingGuard {
    fn drop(&mut self) {
        self.runtime.pace(self.request, None);
    }
}
impl RequestGuard {
    pub fn pacing_source(&self) -> PacingSource {
        PacingSource {
            runtime: self.runtime.clone(),
            request: self.id,
        }
    }
    pub fn pacing(&self) -> PacingGuard {
        self.runtime.pace(self.id, Some(Utc::now()));
        PacingGuard {
            runtime: self.runtime.clone(),
            request: self.id,
        }
    }
    pub fn response_model(&self, model: Option<&str>) {
        if let Some(mut state) = self.runtime.writable() {
            state.model.display_model(&self.session, model);
        }
    }
    pub fn cache_result(&self, result: CacheResult) {
        if let Some(at) = self.move_at
            && let Some(mut state) = self.runtime.writable()
        {
            state.model.move_cache_result(&self.session, at, result);
        }
    }
    pub fn finish(self, end: RequestEnd) {
        if let Some(mut state) = self.runtime.writable() {
            state.model.finish(self.id, end);
        }
    }
}
impl Drop for RequestGuard {
    fn drop(&mut self) {
        if let Some(mut state) = self.runtime.writable() {
            state.model.finish(
                self.id,
                RequestEnd {
                    at: Utc::now(),
                    outcome: RequestOutcome::ClientDrop,
                    status: 0,
                    ttfb_ms: 0,
                    dur_ms: 0,
                    rate_wait_ms: 0,
                    rate_retries: 0,
                    failover: None,
                },
            );
        }
    }
}
impl Runtime {
    fn writable(&self) -> Option<std::sync::MutexGuard<'_, State>> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (!self.frozen.load(Ordering::Acquire)).then_some(state)
    }
    fn pace(&self, request: u64, since: Option<DateTime<Utc>>) {
        if let Some(mut state) = self.writable() {
            state.model.pacing(request, since);
        }
    }

    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                model: Dashboard::new(Local::now().offset().fix(), 300),
                activity: ActivityLog::default(),
                usage: UsageHistory::default(),
                usage_forecasts: crate::usage_forecast::Forecasts::default(),
                forecast_revision: 0,
                forecast_members: None,
                accounts: BTreeMap::new(),
                credits: BTreeMap::new(),
                credit_releases: BTreeMap::new(),
                incomplete: BTreeSet::new(),
                membership_generation: 0,
                routing_revision: None,
                quota_waits: BTreeMap::new(),
                quota_wait_next: 0,
                quota_wait_complete: true,
            }),
            bindings: Mutex::new(Weak::new()),
            events: Mutex::new(None),
            started: Instant::now(),
            // 부팅 1초 안에는 뺄셈이 범위를 벗어나므로 그때는 지금을 쓴다(첫 tick만 최대 1초 늦어진다).
            last_tick: Mutex::new(
                Instant::now()
                    .checked_sub(std::time::Duration::from_secs(1))
                    .unwrap_or_else(Instant::now),
            ),
            next: AtomicU64::new(1),
            frozen: AtomicBool::new(false),
            lookup_root: Mutex::new(None),
            lookup_enabled: AtomicBool::new(false),
            lookups: Mutex::new(VecDeque::new()),
        })
    }
    pub(crate) fn attach(&self, bindings: &Arc<BindingTable>, config: &crate::config::Config) {
        *self.bindings.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(bindings);
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .model
            .active_window_secs = config.routing.active_window_secs;
        self.lookup_enabled
            .store(config.dashboard.resolve_claude_project, Ordering::Release);
        if !config.dashboard.resolve_claude_project {
            *self.lookup_root.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.sync();
    }
    /// Explicit serve wiring only: constructors NEVER discover a profile root.
    /// Merely wiring this path does not scan; authenticated session reads queue work.
    pub fn configure_claude_project_root(&self, root: Option<PathBuf>) -> Result<(), &'static str> {
        if root.as_ref().is_some_and(|root| !root.is_absolute()) {
            return Err("lookup root must be absolute");
        }
        #[cfg(any(test, feature = "testkit"))]
        if root.as_ref().is_some_and(|root| {
            !root
                .components()
                .any(|part| matches!(part,std::path::Component::Normal(name) if name==".sandbox"))
        }) {
            return Err("synthetic lookup root must be inside .sandbox");
        }
        *self.lookup_root.lock().unwrap_or_else(|e| e.into_inner()) = root;
        Ok(())
    }
    #[cfg(feature = "testkit")]
    pub fn set_lookup_root(&self, root: Option<PathBuf>) -> Result<(), &'static str> {
        self.configure_claude_project_root(root)
    }
    fn queue_lookups(&self) {
        if !self.lookup_enabled.load(Ordering::Acquire)
            || self
                .lookup_root
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        {
            return;
        }
        let Some(table) = self.table() else {
            return;
        };
        let mut pending = self.lookups.lock().unwrap_or_else(|e| e.into_inner());
        let remaining = 64usize.saturating_sub(pending.len());
        if remaining == 0 {
            return;
        }
        let ids = {
            let Some(mut state) = self.writable() else {
                return;
            };
            let ids: Vec<_> = state.model.sessions.keys().cloned().collect();
            ids.into_iter()
                .filter(|id| state.model.claude_lookup_admit(id, self.millis()))
                .take(remaining)
                .collect::<BTreeSet<_>>()
        };
        for (id, sid) in table.dashboard_lookup_candidates(&ids) {
            pending.push_back(Lookup { id, sid });
        }
    }
    pub(crate) fn set_events(&self, sender: tokio::sync::broadcast::Sender<serde_json::Value>) {
        *self.events.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
    }
    fn emit(&self, name: &str, data: impl serde::Serialize) {
        if let Some(sender) = self
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = sender.send(serde_json::json!({"event":name,"data":data}));
        }
    }
    fn table(&self) -> Option<Arc<BindingTable>> {
        self.bindings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade()
    }
    fn snapshot_generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .membership_generation
    }
    // The external binding lock is released before this state transaction.
    // Any intervening ensure or snapshot merge invalidates the old snapshot.
    fn merge_snapshot(&self, generation: u64, rows: Vec<BindingGroup>, now: DateTime<Utc>) -> bool {
        let Some(mut state) = self.writable() else {
            return false;
        };
        if state.membership_generation != generation || generation == u64::MAX {
            return false;
        }
        if state.model.sync_bindings(rows, now).is_err() {
            return false;
        }
        state.membership_generation = state.membership_generation.saturating_add(1);
        let retained: BTreeSet<_> = state.model.sessions.keys().cloned().collect();
        state.incomplete.retain(|id| retained.contains(id));
        let incomplete: Vec<_> = state.incomplete.iter().cloned().collect();
        for id in incomplete {
            if let Some(stats) = state.model.sessions.get_mut(&id) {
                stats.truncated = true;
                stats.day.complete = false;
                stats.inflight_known = false;
            }
        }
        true
    }
    fn sync(&self) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        if let Some(table) = self.table() {
            let generation = self.snapshot_generation();
            let now = Utc::now();
            let rows = table.dashboard_snapshot(now);
            self.merge_snapshot(generation, rows, now);
        }
    }
    fn ensure(&self, key: &str, client: Option<ClientKind>) -> Option<SessionId> {
        let table = self.table()?;
        if let Some(kind) = client {
            table.dashboard_client(key, kind);
        }
        let now = Utc::now();
        let row = table.dashboard_group(key, now)?;
        let id = row.id.clone();
        {
            let mut state = self.writable()?;
            state.model.upsert_binding(row, now).ok()?;
            state.membership_generation = state.membership_generation.saturating_add(1);
            if state.incomplete.contains(&id)
                && let Some(stats) = state.model.sessions.get_mut(&id)
            {
                stats.truncated = true;
                stats.day.complete = false;
                stats.inflight_known = false;
            }
        }
        Some(id)
    }
    pub fn incomplete(&self, id: SessionId) {
        let Some(mut state) = self.writable() else {
            return;
        };
        if state.incomplete.len() < GROUP_CAP {
            state.incomplete.insert(id.clone());
        }
        if let Some(stats) = state.model.sessions.get_mut(&id) {
            stats.inflight_known = false;
            stats.truncated = true;
            stats.day.complete = false;
            state.model.dirty(&id);
        }
    }
    pub fn evidence(&self, key: &str, headers: &HeaderMap, label: Option<labels::MemoryLabel>) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let client = ClientView::from_headers(
            header(headers, "originator"),
            header(headers, "user-agent"),
            header(headers, "x-app"),
        );
        if let Some(id) = self.ensure(key, Some(client.kind))
            && let Some(mut state) = self.writable()
        {
            state.model.evidence(
                &id,
                PrivateEvidence::new(
                    label.or_else(|| labels::codex_workspace(headers)),
                    labels::OriginalShortId::from_root_key(key),
                ),
                Some(client),
            );
        }
    }
    pub fn request(
        self: &Arc<Self>,
        key: &str,
        headers: &HeaderMap,
        label: Option<labels::MemoryLabel>,
        at: DateTime<Utc>,
        transport: Transport,
    ) -> Option<RequestGuard> {
        let client = ClientView::from_headers(
            header(headers, "originator"),
            header(headers, "user-agent"),
            header(headers, "x-app"),
        );
        let label = label.or_else(|| {
            key.starts_with("codex:")
                .then(|| labels::codex_workspace(headers))
                .flatten()
        });
        self.request_observed(key, client, label, at, transport)
    }
    pub(crate) fn request_observed(
        self: &Arc<Self>,
        key: &str,
        client: ClientView,
        label: Option<labels::MemoryLabel>,
        at: DateTime<Utc>,
        transport: Transport,
    ) -> Option<RequestGuard> {
        if self.frozen.load(Ordering::Acquire) {
            return None;
        }
        let id = self.ensure(key, Some(client.kind))?;
        let request = self.next.fetch_add(1, Ordering::Relaxed);
        let move_at;
        {
            let mut state = self.writable()?;
            state.model.evidence(
                &id,
                PrivateEvidence::new(label, labels::OriginalShortId::from_root_key(key)),
                Some(client),
            );
            state
                .model
                .start(
                    &id,
                    RequestStart {
                        id: request,
                        at,
                        transport,
                    },
                )
                .ok()?;
            move_at = state.model.sessions.get(&id).and_then(|stats| {
                stats
                    .timeline
                    .iter()
                    .rev()
                    .find(|entry| !entry.reason.is_initial_placement())
                    .map(|entry| entry.at)
            });
            if key != group_root(key) {
                state.model.subagent(&id, key, at);
            }
        }
        Some(RequestGuard {
            runtime: self.clone(),
            id: request,
            session: id,
            move_at,
        })
    }
    pub fn socket(self: &Arc<Self>, key: &str) -> Option<SocketGuard> {
        if self.frozen.load(Ordering::Acquire) {
            return None;
        }
        let session = self.ensure(key, None)?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.writable()?.model.socket_open(id, &session).ok()?;
        Some(SocketGuard {
            runtime: self.clone(),
            id,
        })
    }
    pub fn response_model(&self, key: &str, value: Option<&str>) {
        if let Some(id) = self.ensure(key, None)
            && let Some(mut state) = self.writable()
        {
            state.model.display_model(&id, value);
        }
    }
    pub fn placement(&self, key: &str, from: Option<&str>, to: &str, reason: &str) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let reason = match reason {
            "new" => MoveReason::New,
            "launch_model" => MoveReason::LaunchModel,
            "model_choice" => MoveReason::ModelChoice,
            "forced" => MoveReason::Forced,
            "five_hour_far_move" => MoveReason::FiveHourFarMove,
            "cold_rebalance" => MoveReason::ColdRebalance,
            "reset_hold_timeout" => MoveReason::ResetHoldTimeout,
            "overload" => MoveReason::Overload,
            "reserve_blocked" => MoveReason::ReserveBlocked,
            _ => return,
        };
        let (Some(id), Ok(to)) = (self.ensure(key, None), AccountId::try_from(to.to_owned()))
        else {
            return;
        };
        let from = from.and_then(|s| s.to_owned().try_into().ok());
        let now = Utc::now();
        if let Some(mut state) = self.writable() {
            state.model.placed(
                &id,
                MoveView {
                    at: now,
                    from: from.clone(),
                    to: to.clone(),
                    reason,
                    next_turn_cache: None,
                },
            );
        }
        if !reason.is_initial_placement() {
            self.activity(ActivityInput {
                ts: now,
                kind: ActivityKind::Move,
                provider: if key.starts_with("claude:") {
                    Provider::Claude
                } else {
                    Provider::Codex
                },
                account: from,
                account_to: Some(to),
                notable: true,
                data: ActivityData {
                    session: Some(id),
                    reason: Some(reason),
                    ..Default::default()
                },
            });
        }
    }
    pub fn activity(&self, input: ActivityInput) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let event = self.writable().and_then(|mut state| {
            let event = state.activity.push(input, Utc::now()).ok().flatten()?;
            CreditRelease::track(&mut state.credit_releases, &event);
            Some(event)
        });
        self.emit_activity(event);
    }

    fn emit_activity(&self, event: Option<DiskActivityEvent>) {
        if let Some(event) = event {
            self.emit("activity", serde_json::json!({"event":event}));
        }
    }
    pub fn account_event(
        &self,
        kind: ActivityKind,
        provider: Provider,
        id: Option<&str>,
        outcome: Option<RequestOutcome>,
        expires_at: Option<DateTime<Utc>>,
    ) {
        self.activity(ActivityInput {
            ts: Utc::now(),
            kind,
            provider,
            account: id.and_then(|id| id.to_owned().try_into().ok()),
            account_to: None,
            notable: true,
            data: ActivityData {
                outcome,
                expires_at,
                ..Default::default()
            },
        });
    }
    /// Called under the account store transaction before enabling its observer.
    pub(crate) fn retain_accounts(&self, known: &BTreeSet<String>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let usage_revision = state.usage.revision();
        state.usage.retain_accounts(known);
        state.forecast_members = Some(known.clone());
        let removed = state.usage_forecasts.retain_accounts(known);
        if removed {
            state.forecast_revision += 1;
        }
        state.accounts.retain(|id, _| known.contains(id.as_str()));
        state
            .credit_releases
            .retain(|id, _| known.contains(id.as_str()));
        state.credits.retain(|id, _| known.contains(id.as_str()));
        removed || state.usage.revision() != usage_revision
    }

    /// Called under the account store transaction before enabling its observer.
    /// Startup facts emit no actions, and cannot overwrite an already observed value.
    pub(crate) fn baseline_accounts(&self, accounts: &[crate::accounts::Account]) {
        let Some(mut state) = self.writable() else {
            return;
        };
        for account in accounts {
            let Ok(id) = AccountId::try_from(account.id.clone()) else {
                continue;
            };
            if state.accounts.len() >= 128 && !state.accounts.contains_key(&id) {
                continue;
            }
            state.accounts.entry(id).or_insert(AccountFacts {
                user: account.user_state,
                drain: account.drain,
                credits: account.allow_credits,
                credit_hold: account.quota_credit_releasable,
                quota_cooling: account.quota_cooling.clone(),
            });
        }
    }
    pub fn account_changed(&self, account: &crate::accounts::Account) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let Ok(id) = AccountId::try_from(account.id.clone()) else {
            return;
        };
        let facts = AccountFacts {
            user: account.user_state,
            drain: account.drain,
            credits: account.allow_credits,
            credit_hold: account.quota_credit_releasable,
            quota_cooling: account.quota_cooling.clone(),
        };
        let previous = {
            let Some(mut state) = self.writable() else {
                return;
            };
            if state.accounts.len() >= 128 && !state.accounts.contains_key(&id) {
                return;
            }
            if let Some(known) = &mut state.forecast_members {
                known.insert(account.id.clone());
            }
            state.accounts.insert(id.clone(), facts.clone())
        };
        let Some(old) = previous else {
            return;
        };
        if old == facts {
            return;
        }
        let mut actions = Vec::new();
        if old.user != facts.user {
            actions.push(match facts.user {
                crate::accounts::UserState::Active => SettingAction::Resume,
                crate::accounts::UserState::Paused => SettingAction::Pause,
                crate::accounts::UserState::Disabled => SettingAction::Disable,
            });
        }
        if old.drain != facts.drain {
            actions.push(if facts.drain {
                SettingAction::DrainOn
            } else {
                SettingAction::DrainOff
            });
        }
        if old.credits != facts.credits {
            actions.push(if facts.credits {
                SettingAction::CreditsOn
            } else {
                SettingAction::CreditsOff
            });
        }
        for action in actions {
            let release = old.quota_cooling.as_ref().filter(|q| {
                action == SettingAction::CreditsOn
                    && old.credit_hold
                    && q.reset_at > Utc::now()
                    && matches!(account.health, crate::accounts::Health::Ready)
            });
            self.activity(ActivityInput {
                ts: Utc::now(),
                kind: ActivityKind::AccountChanged,
                provider: account.provider,
                account: Some(id.clone()),
                account_to: None,
                notable: true,
                data: ActivityData {
                    action: Some(action),
                    window: release.and_then(|q| q.window.clone().try_into().ok()),
                    reset_at: release.map(|q| q.reset_at),
                    ..Default::default()
                },
            });
        }
    }
    pub(crate) fn account_health(
        &self,
        account: &crate::accounts::Account,
        from: &crate::accounts::Health,
    ) {
        // The callback precedes account_changed; facts retain the old C5
        // evidence after expiry/early recovery clears the account's evidence.
        let evidence = if matches!(account.health, crate::accounts::Health::Ready) {
            let previous = AccountId::try_from(account.id.clone())
                .ok()
                .and_then(|id| self.writable()?.accounts.get(&id).cloned());
            let now = Utc::now();
            if account.allow_credits
                && previous.as_ref().is_some_and(|old| {
                    !old.credits
                        && old.credit_hold
                        && old.quota_cooling.as_ref().is_none_or(|q| q.reset_at > now)
                })
                && matches!(
                    from,
                    crate::accounts::Health::Cooling {
                        reason: crate::accounts::HealthReason::Quota,
                        until, scope
                    } if scope == "account" && *until > now
                )
            {
                // account_changed emits CreditsOn for this same transaction.
                return;
            }
            previous.and_then(|old| old.quota_cooling)
        } else {
            account.quota_cooling.clone()
        };
        self.health_with_evidence(&account.id, from, &account.health, evidence.as_ref());
    }

    pub fn health(&self, id: &str, from: &crate::accounts::Health, to: &crate::accounts::Health) {
        self.health_with_evidence(id, from, to, None);
    }

    fn health_with_evidence(
        &self,
        id: &str,
        from: &crate::accounts::Health,
        to: &crate::accounts::Health,
        evidence: Option<&crate::accounts::QuotaCooling>,
    ) {
        use crate::accounts::{Health, HealthReason};
        let now = Utc::now();
        let kind = match to {
            Health::NeedsRelogin { .. } => ActivityKind::NeedsRelogin,
            Health::Cooling {
                reason: HealthReason::Quota,
                scope,
                ..
            } if !scope.starts_with("model:") => {
                // Extending a still-active account cooldown is the same episode.
                // Health persistence and the raw health_changed ledger remain independent.
                if matches!(from, Health::Cooling { reason: HealthReason::Quota, scope, until }
                    if !scope.starts_with("model:") && *until > now)
                {
                    return;
                }
                ActivityKind::QuotaReached
            }
            Health::Cooling {
                reason: HealthReason::LinkStale,
                ..
            } => ActivityKind::LinkStale,
            Health::Cooling {
                reason: HealthReason::Payment,
                ..
            } => ActivityKind::Payment,
            Health::Cooling {
                reason: HealthReason::Permission,
                ..
            } => ActivityKind::Permission,
            Health::Cooling {
                reason: HealthReason::StoreError,
                ..
            } => ActivityKind::StoreError,
            Health::Ready if matches!(from,Health::Cooling{reason:HealthReason::Quota,scope,..} if !scope.starts_with("model:")) => {
                ActivityKind::QuotaReset
            }
            _ => return,
        };
        // Health scope is never a window name. Fallback cooldown deadlines
        // are not observed reset evidence; leave unknown fields absent.
        let (window, reset) =
            if matches!(kind, ActivityKind::QuotaReached | ActivityKind::QuotaReset) {
                (
                    evidence.and_then(|e| e.window.clone().try_into().ok()),
                    evidence.map(|e| e.reset_at),
                )
            } else {
                (
                    None,
                    match to {
                        Health::Cooling { until, .. } => Some(*until),
                        _ => None,
                    },
                )
            };
        self.activity(ActivityInput {
            ts: now,
            kind,
            provider: if id.starts_with("cl-") {
                Provider::Claude
            } else {
                Provider::Codex
            },
            account: id.to_owned().try_into().ok(),
            account_to: None,
            notable: true,
            data: ActivityData {
                window,
                reset_at: reset,
                ..Default::default()
            },
        });
    }
    pub fn rate_hold(&self, input: RateHoldObservation) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let event = self
            .writable()
            .and_then(|mut state| state.activity.rate_hold(input, Utc::now()).ok().flatten());
        if let Some(event) = event {
            self.emit("activity", serde_json::json!({"event":event}));
        }
    }
    /// Display-only input before chart deduplication; never replay persisted quota.
    pub fn observe_usage_forecast(
        &self,
        id: &str,
        name: &str,
        used_pct: f64,
        reset_at: Option<DateTime<Utc>>,
        observed_at: DateTime<Utc>,
    ) {
        if observed_at > Utc::now() || AccountId::try_from(id.to_owned()).is_err() {
            return;
        }
        if let Some(mut state) = self.writable()
            && state
                .forecast_members
                .as_ref()
                .is_none_or(|known| known.contains(id))
        {
            state.forecast_revision += 1;
            state
                .usage_forecasts
                .observe(id, name, used_pct, reset_at, observed_at);
        }
    }
    // Take the clock reading after acquiring the same lock as observation.
    // A report accepted while the admin request waited must not appear future-dated.
    pub(crate) fn current_usage_forecast(
        &self,
        id: &str,
        count_changed_at: Option<DateTime<Utc>>,
    ) -> crate::usage_forecast::AccountUsageForecast {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.usage_forecasts.view(id, Utc::now(), count_changed_at)
    }

    /// Observation-only read. Selection must never wait on dashboard activity.
    pub(crate) fn try_count_change(&self, id: &str) -> Result<crate::bindings::CountChange, ()> {
        self.bindings
            .try_lock()
            .map_err(|_| ())?
            .upgrade()
            .ok_or(())?
            .try_count_change(id)
    }

    pub(crate) fn try_placement_usage_forecast(
        &self,
        id: &str,
        now: DateTime<Utc>,
        count_changed_at: Option<DateTime<Utc>>,
    ) -> Option<crate::usage_forecast::AccountUsageForecast> {
        let state = self.state.try_lock().ok()?;
        Some(state.usage_forecasts.view(id, now, count_changed_at))
    }
    pub fn usage_forecast(
        &self,
        id: &str,
        now: DateTime<Utc>,
        count_changed_at: Option<DateTime<Utc>>,
    ) -> crate::usage_forecast::AccountUsageForecast {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .usage_forecasts
            .view(id, now, count_changed_at)
    }
    pub fn observe_forecast_reset(
        &self,
        id: &str,
        name: &str,
        reset_at: DateTime<Utc>,
        observed_at: DateTime<Utc>,
    ) {
        if observed_at > Utc::now() || AccountId::try_from(id.to_owned()).is_err() {
            return;
        }
        if let Some(mut state) = self.writable()
            && state
                .forecast_members
                .as_ref()
                .is_none_or(|known| known.contains(id))
        {
            state.forecast_revision += 1;
            state
                .usage_forecasts
                .observe_reset(id, name, reset_at, observed_at);
        }
    }
    pub fn observe_credit_forecast(&self, id: &str, balance: f64, observed_at: DateTime<Utc>) {
        if observed_at > Utc::now() || AccountId::try_from(id.to_owned()).is_err() {
            return;
        }
        if let Some(mut state) = self.writable()
            && state
                .forecast_members
                .as_ref()
                .is_none_or(|known| known.contains(id))
        {
            state.forecast_revision += 1;
            state
                .usage_forecasts
                .observe_credit(id, balance, observed_at);
        }
    }
    pub fn usage(&self, input: UsageObservation) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let id = input.account.clone();
        let serving = input.credits.as_ref().map(|c| c.serving);
        let at = input.observed_at;
        let (transition, renewal) = {
            let Some(mut state) = self.writable() else {
                return;
            };
            let renewed = input.window.as_ref().is_some_and(|w| {
                state
                    .credit_releases
                    .get(&id)
                    .is_some_and(|r| r.renewed(w, at))
                    && state
                        .usage
                        .last_window_observation(&id, &w.name)
                        .is_none_or(|prev| at > prev)
            });
            let Ok(spent) = state.usage.observe(input, Utc::now()) else {
                return;
            };
            let renewal = if renewed {
                let r = &state.credit_releases[&id];
                let reset = ActivityInput {
                    ts: at,
                    kind: ActivityKind::QuotaReset,
                    provider: Provider::Codex,
                    account: Some(id.clone()),
                    account_to: None,
                    notable: true,
                    data: ActivityData {
                        window: Some(r.window.clone()),
                        reset_at: Some(at),
                        ..Default::default()
                    },
                };
                let event = state.activity.push(reset, Utc::now()).ok().flatten();
                if event.is_some() {
                    state.credit_releases.remove(&id);
                }
                event
            } else {
                None
            };
            let transition = serving.and_then(|serving| {
                if state.credits.len() >= 128 && !state.credits.contains_key(&id) {
                    return None;
                }
                let old = state.credits.insert(id.clone(), serving);
                (old != Some(serving) && (old.is_some() || serving)).then_some((serving, spent))
            });
            (transition, renewal)
        };
        self.emit_activity(renewal);
        if let Some((serving, spent)) = transition {
            self.activity(ActivityInput {
                ts: at,
                kind: if serving {
                    ActivityKind::CreditsStarted
                } else {
                    ActivityKind::CreditsStopped
                },
                provider: if id.as_str().starts_with("cl-") {
                    Provider::Claude
                } else {
                    Provider::Codex
                },
                account: Some(id),
                account_to: None,
                notable: true,
                data: ActivityData {
                    credits_used: spent,
                    ..Default::default()
                },
            });
        }
    }
    /// Called only after the native wait engine has admitted its fixed envelope.
    pub(crate) fn quota_wait(
        self: &Arc<Self>,
        key: &str,
        source: &str,
        reset_at: DateTime<Utc>,
        deadline: tokio::time::Instant,
    ) -> Option<QuotaWaitGuard> {
        if key.is_empty() || source.is_empty() {
            return None;
        }
        let now = Utc::now();
        if reset_at <= now || deadline <= tokio::time::Instant::now() {
            return None;
        }
        let row = self.table()?.dashboard_quota_wait_row(key, source)?;
        let session = row.id.clone();
        let account = row.account.clone();
        let mut state = self.writable()?;
        Self::prune_quota_waits(&mut state, now, Instant::now());
        let Some(id) = state.quota_wait_next.checked_add(1) else {
            state.quota_wait_complete = false;
            state.model.resync = true;
            return None;
        };
        if state.quota_waits.len() >= QUOTA_WAIT_CAP {
            state.quota_wait_complete = false;
            state.model.resync = true;
            return None;
        }
        if state.model.upsert_binding(row, now).is_err() {
            state.quota_wait_complete = false;
            state.model.resync = true;
            return None;
        }
        state.membership_generation = state.membership_generation.saturating_add(1);
        state.quota_wait_next = id;
        state.quota_waits.insert(
            id,
            QuotaWaitEntry {
                session: session.clone(),
                account,
                reset_at,
                deadline: deadline.into_std(),
            },
        );
        state.model.notify_changed(&session);
        Some(QuotaWaitGuard {
            runtime: Arc::downgrade(self),
            id,
        })
    }
    fn prune_quota_waits(state: &mut State, now: DateTime<Utc>, mono: Instant) {
        let expired: Vec<_> = state
            .quota_waits
            .iter()
            .filter(|(_, w)| w.reset_at <= now || w.deadline <= mono)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(wait) = state.quota_waits.remove(&id) {
                state.model.notify_changed(&wait.session);
            }
        }
    }
    fn enrich_sessions(&self, rows: &mut [SessionSummary]) {
        // Binding/policy reads finish before taking dashboard state. There is
        // no dashboard -> Data nested lock and no policy-thread callback.
        let routing = self
            .table()
            .map(|table| table.dashboard_routing_snapshot())
            .unwrap_or_default();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let live = !self.frozen.load(Ordering::Acquire);
        if live {
            Self::prune_quota_waits(&mut state, Utc::now(), Instant::now());
        }
        // Identity adoption/movement during a wait must not turn an unmatched
        // live token into a fabricated zero on the new canonical row.
        let complete = live
            && state.quota_wait_complete
            && state.quota_waits.values().all(|wait| {
                routing
                    .get(&wait.session)
                    .and_then(Option::as_ref)
                    .is_some_and(|(account, _)| account == &wait.account)
            });
        let mut totals: BTreeMap<(SessionId, AccountId), QuotaWaitView> = BTreeMap::new();
        if complete {
            for wait in state.quota_waits.values() {
                let key = (wait.session.clone(), wait.account.clone());
                totals
                    .entry(key)
                    .and_modify(|view| {
                        view.waiting += 1; // Bounded by QUOTA_WAIT_CAP.
                        view.reset_at = view.reset_at.min(wait.reset_at);
                    })
                    .or_insert(QuotaWaitView {
                        waiting: 1,
                        reset_at: wait.reset_at,
                    });
            }
        }
        for row in rows {
            row.routing = routing
                .get(&row.id)
                .and_then(Option::as_ref)
                .filter(|(account, _)| account == &row.account)
                .map(|(_, routing)| routing.clone());
            row.quota_wait_known = complete && row.routing.is_some();
            row.quota_wait = if row.quota_wait_known {
                totals.get(&(row.id.clone(), row.account.clone())).cloned()
            } else {
                None
            };
        }
    }
    pub fn sessions(&self, range: SessionRange) -> SessionsView {
        self.sync();
        self.queue_lookups();
        let mut view = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .model
            .sessions(range, Utc::now());
        self.enrich_sessions(&mut view.sessions);
        view
    }
    pub fn detail(&self, id: &SessionId) -> Option<SessionDetail> {
        self.sync();
        self.queue_lookups();
        let mut detail = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .model
            .detail(id, Utc::now())?;
        self.enrich_sessions(std::slice::from_mut(&mut detail.session));
        Some(detail)
    }
    pub fn activity_page(
        &self,
        since: Option<u64>,
        limit: usize,
        days: u8,
    ) -> Result<ActivityPage, Invalid> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .activity
            .query(since, limit, days, Utc::now())
    }
    pub fn usage_page(&self, hours: u8) -> Result<UsageView, Invalid> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .usage
            .query(hours, Utc::now())
    }
    fn millis(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    /// Called on the ONE existing writer, including when its bounded command queue is full.
    pub(crate) fn tick(&self) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        {
            let mut last = self.last_tick.lock().unwrap_or_else(|e| e.into_inner());
            if last.elapsed() < std::time::Duration::from_secs(1) {
                return;
            }
            *last = Instant::now();
        }
        self.sync();
        // Policy publication can be independent of binding membership. GETs
        // enrich synchronously; the existing tick asks streaming clients to
        // refetch without adding a callback/lock edge on policy writers.
        let revision = self.table().map(|table| table.policies.plan(None).revision);
        let changes = {
            let Some(mut state) = self.writable() else {
                return;
            };
            if state.routing_revision != revision {
                state.routing_revision = revision;
                state.model.resync = true;
            }
            Self::prune_quota_waits(&mut state, Utc::now(), Instant::now());
            state.activity.prune(Utc::now());
            state.usage.advance(Utc::now());
            state.model.take_changes(self.millis())
        };
        if let Some(changes) = changes {
            self.emit("sessions_changed", changes);
        }
        // One bounded filename scan/tick, off the request/runtime hot path.
        let lookup = self
            .lookups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        if let Some(lookup) = lookup {
            let root = self
                .lookup_root
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(label) = root.and_then(|root| super::resolver::scan(&root, &lookup.sid))
                && let Some(mut state) = self.writable()
            {
                state
                    .model
                    .evidence(&lookup.id, PrivateEvidence::new(Some(label), None), None);
            }
        }
    }
    pub(crate) fn restore_forecasts(&self, forecasts: crate::usage_forecast::Forecasts) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.usage_forecasts = forecasts;
        // Rewrite after validation so stale or removed entries disappear on disk.
        state.forecast_revision += 1;
    }
    pub(crate) fn forecast_snapshot(&self) -> crate::usage_forecast::Forecasts {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .usage_forecasts
            .clone()
    }
    pub(crate) fn revisions(&self) -> (u64, u64, u64) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (
            state.activity.revision(),
            state.usage.revision(),
            state.forecast_revision,
        )
    }
    pub(crate) fn archive(&self, activity: bool, usage: bool) -> Archive {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Archive {
            activity: activity.then(|| state.activity.clone()),
            usage: usage.then(|| state.usage.clone()),
        }
    }
    pub(crate) fn restore(&self, activity: ActivityLog, usage: UsageHistory) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.credit_releases.clear();
        for event in activity.retained_events() {
            CreditRelease::track(&mut state.credit_releases, event);
        }
        state.activity = activity;
        state.usage = usage;
    }
    pub(crate) fn freeze(&self) {
        {
            let _state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.frozen.store(true, Ordering::Release);
        }
        self.lookups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}
#[cfg(windows)]
#[path = "runtime/takeover.rs"]
mod takeover;

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}
pub fn request_outcome(outcome: &str) -> RequestOutcome {
    match outcome {
        "ok" | "paid_ok" | "success" | "updated" | "completed" | "ws_complete" => {
            RequestOutcome::Ok
        }
        "rate_hold_ok" => RequestOutcome::RateHoldOk,
        "client_drop" => RequestOutcome::ClientDrop,
        "rate_429" | "relayed_rate_429" | "rate_hold_relayed_429" => RequestOutcome::RelayedRate429,
        "network_error" => RequestOutcome::NetworkError,
        _ => RequestOutcome::UpstreamError,
    }
}

#[cfg(test)]
mod tests {
    fn n5c_ui_fixture() -> (tempfile::TempDir, Arc<BindingTable>, Arc<Runtime>) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r13-part-c/n5c-ui-fixtures");
        std::fs::create_dir_all(&root).unwrap();
        let home = qb_testkit::fixture::tempdir_in(root).unwrap();
        let config = crate::config::Config::default();
        let table = BindingTable::new(home.path(), config.routing.clone()).unwrap();
        table
            .import(serde_json::json!({"schema":1,"bindings":[{
                "key":"codex:synthetic-ui-root", "account":"cx-abc123", "last_used":Utc::now()
            }]}))
            .unwrap();
        let runtime = Runtime::new();
        runtime.attach(&table, &config);
        (home, table, runtime)
    }

    #[test]
    fn n5c_ui_actual_routing_projection_refreshes_without_ledger_or_binding_change() {
        let (_home, table, runtime) = n5c_ui_fixture();
        let key = "codex:synthetic-ui-root";
        let id = SessionId::from_key(key);
        let before = runtime.detail(&id).unwrap();
        let authority = before.session.routing.unwrap();
        assert_eq!(authority.action_id, crate::routing::session_id(key));
        assert_eq!(authority.action_id.len(), 64);
        assert_eq!(id.as_str().len(), 12);
        assert_eq!(authority.on_5h_limit, crate::routing::On5hLimit::Wait);
        table
            .set_routing_session_urgent(&authority.action_id, crate::routing::On5hLimit::Move)
            .unwrap();
        let after = runtime.detail(&id).unwrap();
        assert_eq!(
            after.session.routing.unwrap().on_5h_limit,
            crate::routing::On5hLimit::Move
        );
        assert_eq!(after.session.account.as_str(), "cx-abc123");
        assert_eq!(after.session.id, id);
        assert!(after.session.quota_wait_known);
        assert!(after.session.quota_wait.is_none());
        assert!(after.session.pacing_wait.is_none());
        let wire = serde_json::to_string(&runtime.sessions(SessionRange::All)).unwrap();
        assert!(
            !wire.contains(key),
            "projection must not expose raw session key"
        );
    }

    #[test]
    fn n5c_ui_wait_guard_counts_distinct_lifetimes_and_keeps_fixed_resets() {
        let (_home, _table, runtime) = n5c_ui_fixture();
        let key = "codex:synthetic-ui-root";
        let id = SessionId::from_key(key);
        let reset = Utc::now() + chrono::Duration::minutes(2);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        assert!(
            runtime
                .quota_wait(key, "cx-def456", reset, deadline)
                .is_none()
        );
        let first = runtime
            .quota_wait(key, "cx-abc123", reset, deadline)
            .unwrap();
        let second = runtime
            .quota_wait(
                key,
                "cx-abc123",
                reset + chrono::Duration::seconds(10),
                deadline,
            )
            .unwrap();
        let view = runtime.detail(&id).unwrap().session;
        assert_eq!(
            view.quota_wait.unwrap(),
            QuotaWaitView {
                waiting: 2,
                reset_at: reset
            }
        );
        assert!(view.pacing_wait.is_none());
        drop(first);
        assert_eq!(
            runtime.detail(&id).unwrap().session.quota_wait.unwrap(),
            QuotaWaitView {
                waiting: 1,
                reset_at: reset + chrono::Duration::seconds(10)
            }
        );
        drop(second);
        assert!(runtime.detail(&id).unwrap().session.quota_wait.is_none());
        assert!(runtime.state.lock().unwrap().quota_waits.is_empty());
    }

    #[test]
    fn n5c_ui_wait_guard_expiry_never_resurrects_and_ids_fail_closed() {
        let (_home, _table, runtime) = n5c_ui_fixture();
        let key = "codex:synthetic-ui-root";
        let reset = Utc::now() + chrono::Duration::minutes(2);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let guard = runtime
            .quota_wait(key, "cx-abc123", reset, deadline)
            .unwrap();
        {
            let mut state = runtime.state.lock().unwrap();
            Runtime::prune_quota_waits(&mut state, reset, Instant::now());
            assert!(state.quota_waits.is_empty());
            state.quota_wait_next = u64::MAX;
        }
        assert!(
            runtime
                .quota_wait(key, "cx-abc123", reset, deadline)
                .is_none()
        );
        drop(guard);
        let view = runtime.detail(&SessionId::from_key(key)).unwrap().session;
        assert!(!view.quota_wait_known);
        assert!(view.quota_wait.is_none());
        assert!(runtime.state.lock().unwrap().quota_waits.is_empty());
    }

    #[test]
    fn n5c_ui_wait_capacity_marks_unknown_sticky_instead_of_partial_zero() {
        let (_home, _table, runtime) = n5c_ui_fixture();
        let key = "codex:synthetic-ui-root";
        let id = SessionId::from_key(key);
        let reset = Utc::now() + chrono::Duration::minutes(2);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        {
            let mut state = runtime.state.lock().unwrap();
            // Pure bounded-owner capacity fixture, not quota proof authority.
            for n in 1..=QUOTA_WAIT_CAP as u64 {
                state.quota_waits.insert(
                    n,
                    QuotaWaitEntry {
                        session: id.clone(),
                        account: "cx-abc123".to_owned().try_into().unwrap(),
                        reset_at: reset,
                        deadline: deadline.into_std(),
                    },
                );
            }
            state.quota_wait_next = QUOTA_WAIT_CAP as u64;
        }
        assert!(
            runtime
                .quota_wait(key, "cx-abc123", reset, deadline)
                .is_none()
        );
        let view = runtime.detail(&id).unwrap().session;
        assert!(!view.quota_wait_known);
        assert!(view.quota_wait.is_none());
        assert_eq!(
            runtime.state.lock().unwrap().quota_waits.len(),
            QUOTA_WAIT_CAP
        );
        runtime.state.lock().unwrap().quota_waits.clear();
        assert!(!runtime.detail(&id).unwrap().session.quota_wait_known);
    }

    #[test]
    fn credit_pace_includes_a_report_received_after_the_list_started() {
        let runtime = super::Runtime::new();
        let id = "cx-123abc";
        let last = chrono::Utc::now();
        let list_started = last - chrono::Duration::seconds(1);
        for (minutes, balance) in [(12, 120.), (6, 114.), (0, 108.)] {
            runtime.observe_credit_forecast(id, balance, last - chrono::Duration::minutes(minutes));
        }
        assert!(
            runtime
                .usage_forecast(id, list_started, None)
                .credit
                .is_none()
        );
        let fresh = runtime.current_usage_forecast(id, None);
        let credit = fresh.credit.unwrap();
        assert_eq!(credit.balance, 108.);
        assert!((credit.recent_credits_per_hour.unwrap() - 60.).abs() < 1.);
    }

    #[test]
    fn r13_forecast_runtime_rejects_future_and_restarts_cold() {
        let runtime = super::Runtime::new();
        let now = chrono::Utc::now();
        let start = now - chrono::Duration::minutes(10);
        for (minutes, used) in [(0, 10.0), (5, 12.0), (10, 14.0)] {
            runtime.observe_usage_forecast(
                "cx-123abc",
                "5h",
                used,
                Some(now + chrono::Duration::hours(2)),
                start + chrono::Duration::minutes(minutes),
            );
        }
        let forecast = runtime.usage_forecast("cx-123abc", now, Some(start));
        assert_eq!(forecast.windows[0].recent_pct_per_hour, Some(24.0));
        assert!(forecast.windows[0].changing);
        runtime.observe_usage_forecast(
            "cx-123abc",
            "5h",
            99.,
            None,
            now + chrono::Duration::hours(1),
        );
        assert_eq!(
            runtime.usage_forecast("cx-123abc", now, None).windows[0].used_pct,
            14.0
        );
        assert!(
            super::Runtime::new()
                .usage_forecast("cx-123abc", now, None)
                .windows
                .is_empty()
        );
    }
    use super::*;
    fn release_with_credits(reset: DateTime<Utc>) -> (Arc<Runtime>, AccountId) {
        use crate::accounts::{Health, HealthReason, QuotaCooling};
        let runtime = Runtime::new();
        let mut account = crate::accounts::health::tests::fixture();
        let now = Utc::now();
        account.allow_credits = false;
        account.quota_credit_releasable = true;
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until: reset,
            scope: "account".into(),
        };
        account.quota_cooling = Some(QuotaCooling {
            window: "7d".into(),
            reset_at: reset,
            started_at: now - chrono::Duration::days(7),
        });
        runtime.baseline_accounts(&[account.clone()]);
        let old = account.health.clone();
        account.allow_credits = true;
        account.health = Health::Ready;
        account.quota_cooling = None;
        account.quota_credit_releasable = false;
        runtime.account_health(&account, &old);
        runtime.account_changed(&account);
        (runtime, account.id.try_into().unwrap())
    }

    #[test]
    fn credits_on_after_expiry_keeps_the_scheduled_reset() {
        let (runtime, _) = release_with_credits(Utc::now() - chrono::Duration::minutes(1));
        let events = runtime.activity_page(None, 100, 1).unwrap().events;
        assert_eq!(events.len(), 2);
        assert!(events.iter().any(|e| e.kind == ActivityKind::QuotaReset));
        assert!(runtime.state.lock().unwrap().credit_releases.is_empty());
    }

    #[test]
    fn credits_on_releases_hold_without_reset_until_a_fresh_window() {
        let reset = Utc::now() + chrono::Duration::days(6);
        let (runtime, id) = release_with_credits(reset);
        let events = || runtime.activity_page(None, 100, 1).unwrap().events;
        assert_eq!(events().len(), 1);
        assert_eq!(events()[0].data.action, Some(SettingAction::CreditsOn));
        let observe = |name: &str, pct, at| {
            runtime.usage(UsageObservation {
                account: id.clone(),
                observed_at: Utc::now(),
                window: Some(WindowObservation {
                    name: name.to_owned().try_into().unwrap(),
                    scope: WindowScope::Account,
                    used_pct: pct,
                    reset_at: at,
                }),
                credits: None,
            })
        };
        observe("7d", Some(99.0), Some(reset));
        observe("5h", Some(0.0), Some(reset));
        observe("7d", None, Some(reset));
        assert_eq!(events().len(), 1);
        // An explicitly reset weekly limit can fall before the previous deadline.
        observe("7d", Some(0.0), Some(reset));
        observe("7d", Some(0.0), Some(reset));
        let all = events();
        assert_eq!(all.len(), 2);
        assert_eq!(
            all.iter()
                .filter(|e| e.kind == ActivityKind::QuotaReset)
                .count(),
            1
        );
    }

    #[test]
    fn restored_credit_release_waits_for_newer_evidence_of_scheduled_renewal() {
        let runtime = Runtime::new();
        let id = AccountId::try_from(crate::accounts::health::tests::fixture().id).unwrap();
        let now = Utc::now();
        let due = now - chrono::Duration::minutes(2);
        let window = WindowName::try_from("7d".to_owned()).unwrap();
        runtime.activity(ActivityInput {
            ts: due - chrono::Duration::minutes(5),
            kind: ActivityKind::AccountChanged,
            provider: Provider::Codex,
            account: Some(id.clone()),
            account_to: None,
            notable: true,
            data: ActivityData {
                action: Some(SettingAction::CreditsOn),
                window: Some(window.clone()),
                reset_at: Some(due),
                ..Default::default()
            },
        });
        let observe = |observed_at, pct, reset_at| UsageObservation {
            account: id.clone(),
            observed_at,
            window: Some(WindowObservation {
                name: window.clone(),
                scope: WindowScope::Account,
                used_pct: Some(pct),
                reset_at: Some(reset_at),
            }),
            credits: None,
        };
        let last = now - chrono::Duration::minutes(1);
        runtime.usage(observe(last, 100.0, due));
        let (activity, usage) = {
            let state = runtime.state.lock().unwrap();
            (
                state.activity.compact_jsonl().unwrap(),
                state.usage.snapshot_json().unwrap(),
            )
        };
        let restored = Runtime::new();
        restored.restore(
            ActivityLog::restore_jsonl(&activity, now).unwrap(),
            UsageHistory::restore_json(&usage, now).unwrap(),
        );
        let next = due + chrono::Duration::days(7);
        restored.usage(observe(due, 0.0, next));
        restored.usage(observe(last, 0.0, next));
        assert_eq!(
            restored.activity_page(None, 100, 1).unwrap().events.len(),
            1
        );
        restored.usage(observe(now, 99.5, next));
        let events = restored.activity_page(None, 100, 1).unwrap().events;
        assert_eq!(events.len(), 2);
        let reset = events
            .iter()
            .find(|e| e.kind == ActivityKind::QuotaReset)
            .unwrap();
        assert_eq!(reset.data.window.as_ref(), Some(&window));
        assert_eq!(reset.ts, now);
    }

    #[test]
    fn r101_activity_carries_c5_window_through_reached_extension_and_reset() {
        use crate::accounts::{Health, HealthReason, QuotaCooling};
        for name in ["5h", "7d", "43200m", "primary"] {
            let runtime = Runtime::new();
            let mut account = crate::accounts::health::tests::fixture();
            runtime.baseline_accounts(&[account.clone()]);
            let now = Utc::now();
            let reset = now + chrono::Duration::hours(2);
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: reset,
                scope: "account".into(),
            };
            account.quota_cooling = Some(QuotaCooling {
                window: name.into(),
                reset_at: reset,
                started_at: now,
            });
            runtime.account_health(&account, &Health::Ready);
            runtime.account_changed(&account);
            let old = account.health.clone();
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: reset + chrono::Duration::seconds(1),
                scope: "account".into(),
            };
            account.quota_cooling.as_mut().unwrap().reset_at += chrono::Duration::seconds(1);
            runtime.account_health(&account, &old);
            runtime.account_changed(&account);
            let old = account.health.clone();
            account.health = Health::Ready;
            account.quota_cooling = None;
            runtime.account_health(&account, &old);
            runtime.account_changed(&account);
            let events = runtime.activity_page(None, 100, 1).unwrap().events;
            assert_eq!(events.len(), 2, "extension must remain one episode");
            for kind in [ActivityKind::QuotaReached, ActivityKind::QuotaReset] {
                let event = events.iter().find(|e| e.kind == kind).unwrap();
                assert_eq!(event.data.window.as_ref().unwrap().as_str(), name);
                assert_eq!(
                    event.data.reset_at,
                    Some(if kind == ActivityKind::QuotaReset {
                        reset + chrono::Duration::seconds(1)
                    } else {
                        reset
                    })
                );
            }
        }
    }

    #[test]
    fn r101_activity_unknown_window_does_not_use_account_scope_or_hold_deadline() {
        use crate::accounts::{Health, HealthReason};
        let runtime = Runtime::new();
        let mut account = crate::accounts::health::tests::fixture();
        runtime.baseline_accounts(&[account.clone()]);
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until: Utc::now() + chrono::Duration::minutes(5),
            scope: "account".into(),
        };
        runtime.account_health(&account, &Health::Ready);
        let events = runtime.activity_page(None, 100, 1).unwrap().events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, ActivityKind::QuotaReached);
        assert!(events[0].data.window.is_none());
        assert!(events[0].data.reset_at.is_none());
    }

    #[test]
    fn r101_activity_restored_cooling_keeps_reset_window_and_unknown_stays_unknown() {
        use crate::accounts::{Health, HealthReason, QuotaCooling};
        for known in [false, true] {
            let runtime = Runtime::new();
            let mut account = crate::accounts::health::tests::fixture();
            let reset = Utc::now() + chrono::Duration::hours(1);
            account.health = Health::Cooling {
                reason: HealthReason::Quota,
                until: reset,
                scope: "account".into(),
            };
            account.quota_cooling = known.then(|| QuotaCooling {
                window: "43200m".into(),
                reset_at: reset,
                started_at: Utc::now(),
            });
            runtime.baseline_accounts(&[account.clone()]);
            let old = account.health.clone();
            account.health = Health::Ready;
            account.quota_cooling = None;
            runtime.account_health(&account, &old);
            let events = runtime.activity_page(None, 100, 1).unwrap().events;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].kind, ActivityKind::QuotaReset);
            assert_eq!(
                events[0].data.window.as_ref().map(WindowName::as_str),
                known.then_some("43200m")
            );
            assert_eq!(events[0].data.reset_at, known.then_some(reset));
        }
    }

    #[test]
    fn r10_quota_activity_suppresses_only_continuous_account_cooling() {
        use crate::accounts::{Health, HealthReason};
        let now = Utc::now();
        let quota = |scope: &str, until| Health::Cooling {
            reason: HealthReason::Quota,
            scope: scope.into(),
            until,
        };
        let deadline = now + chrono::Duration::hours(2);
        let account = quota("account", deadline);
        let extended = quota("account", deadline + chrono::Duration::milliseconds(1));
        let relogin = Health::NeedsRelogin {
            reason: "synthetic".into(),
            since: now,
        };
        for (from, to, expected) in [
            (
                Health::Ready,
                account.clone(),
                Some(ActivityKind::QuotaReached),
            ),
            (account.clone(), account.clone(), None),
            (account.clone(), extended, None),
            (
                quota("model:synthetic", deadline),
                account.clone(),
                Some(ActivityKind::QuotaReached),
            ),
            (
                quota("account", now - chrono::Duration::seconds(1)),
                account.clone(),
                Some(ActivityKind::QuotaReached),
            ),
            (
                account.clone(),
                Health::Ready,
                Some(ActivityKind::QuotaReset),
            ),
            (
                account.clone(),
                relogin.clone(),
                Some(ActivityKind::NeedsRelogin),
            ),
            (relogin, account.clone(), Some(ActivityKind::QuotaReached)),
            (
                Health::Cooling {
                    reason: HealthReason::LinkStale,
                    scope: "account".into(),
                    until: deadline,
                },
                account.clone(),
                Some(ActivityKind::QuotaReached),
            ),
            (account, quota("model:synthetic", deadline), None),
        ] {
            let runtime = Runtime::new();
            runtime.health("cx-123abc", &from, &to);
            let kinds: Vec<_> = runtime
                .activity_page(None, 100, 1)
                .unwrap()
                .events
                .into_iter()
                .map(|e| e.kind)
                .collect();
            assert_eq!(
                kinds,
                expected.into_iter().collect::<Vec<_>>(),
                "{from:?} -> {to:?}"
            );
        }
    }

    #[test]
    fn r10_quota_activity_preserves_same_reset_reentry_after_ready_or_relogin() {
        use crate::accounts::{Health, HealthReason};
        let now = Utc::now();
        let quota = Health::Cooling {
            reason: HealthReason::Quota,
            scope: "account".into(),
            until: now + chrono::Duration::hours(2),
        };
        for middle in [
            Health::Ready,
            Health::NeedsRelogin {
                reason: "synthetic".into(),
                since: now,
            },
        ] {
            let runtime = Runtime::new();
            runtime.health("cx-123abc", &Health::Ready, &quota);
            runtime.health("cx-123abc", &quota, &middle);
            runtime.health("cx-123abc", &middle, &quota);
            let events = runtime.activity_page(None, 100, 1).unwrap().events;
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == ActivityKind::QuotaReached)
                    .count(),
                2
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == ActivityKind::QuotaReset)
                    .count(),
                usize::from(middle == Health::Ready)
            );
        }
    }

    #[test]
    fn r7_stale_empty_snapshot_cannot_remove_ensured_row_before_request_start() {
        let home = qb_testkit::fixture::tempdir_in(
            std::env::current_exe()
                .unwrap()
                .canonicalize()
                .unwrap()
                .parent()
                .unwrap(),
        )
        .unwrap();
        let config = crate::config::Config::default();
        let table = BindingTable::new(home.path(), config.routing.clone()).unwrap();
        let runtime = Runtime::new();
        runtime.attach(&table, &config);
        let generation = runtime.snapshot_generation();
        let now = Utc::now();
        let rows = table.dashboard_snapshot(now);
        assert!(rows.is_empty());
        let (release, held) = std::sync::mpsc::sync_channel(0);
        let old_reader = runtime.clone();
        let merger = std::thread::spawn(move || {
            held.recv().unwrap();
            old_reader.merge_snapshot(generation, rows, now)
        });
        let key = "codex:snapshot-race-fixture";
        let id = SessionId::from_key(key);
        table.import(serde_json::json!({"schema":1,"bindings":[{"key":key,"account":"cx-123abc","last_used":Utc::now()}]})).unwrap();
        assert_eq!(runtime.ensure(key, None), Some(id.clone()));
        runtime.evidence(
            key,
            &HeaderMap::new(),
            labels::MemoryLabel::new("preserved", labels::LabelSource::Launcher),
        );
        // Reproduce the vulnerable interval: ensure inserted the row, but no
        // request/socket handle exists yet to protect it from sync_bindings.
        assert!(
            runtime.state.lock().unwrap().model.sessions[&id]
                .live
                .is_empty()
        );
        release.send(()).unwrap();
        assert!(!merger.join().unwrap());
        assert_eq!(
            runtime
                .state
                .lock()
                .unwrap()
                .model
                .detail(&id, Utc::now())
                .unwrap()
                .session
                .label
                .unwrap()
                .text,
            "preserved"
        );
        let request = runtime
            .request(key, &HeaderMap::new(), None, Utc::now(), Transport::Http)
            .unwrap();
        let pacing = request.pacing();
        // A current snapshot can still merge; the stale one cannot replay.
        let current = runtime.snapshot_generation();
        let rows = table.dashboard_snapshot(Utc::now());
        assert!(runtime.merge_snapshot(current, rows.clone(), Utc::now()));
        assert!(!runtime.merge_snapshot(current, rows, Utc::now()));
        let detail = runtime
            .state
            .lock()
            .unwrap()
            .model
            .detail(&id, Utc::now())
            .unwrap();
        assert_eq!(detail.session.inflight.requests, 1);
        assert_eq!(detail.session.pacing_wait.unwrap().waiting, 1);
        assert_eq!(detail.session.requests_today, 1);
        assert_eq!(detail.session.label.unwrap().text, "preserved");
        drop(pacing);
        request.finish(RequestEnd {
            at: Utc::now(),
            outcome: RequestOutcome::Ok,
            status: 200,
            ttfb_ms: 1,
            dur_ms: 2,
            rate_wait_ms: 0,
            rate_retries: 0,
            failover: None,
        });
        let detail = runtime
            .state
            .lock()
            .unwrap()
            .model
            .detail(&id, Utc::now())
            .unwrap();
        assert_eq!(detail.session.inflight.requests, 0);
        assert_eq!(detail.session.requests_today, 1);
        assert_eq!(detail.recent_requests.len(), 1);
    }
    #[test]
    fn r7_default_constructor_never_discovers_profile_and_filename_lookup_is_lazy_explicit() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r7-filename-tests");
        std::fs::create_dir_all(&base).unwrap();
        let temp = qb_testkit::fixture::tempdir_in(base).unwrap();
        let projects = temp.path().join("projects");
        std::fs::create_dir_all(projects.join("fixture-private-folder")).unwrap();
        std::fs::write(
            projects.join("fixture-private-folder/filename-fixture.jsonl"),
            [0xff, 0xfe],
        )
        .unwrap();
        let config = crate::config::Config::default();
        assert!(config.dashboard.resolve_claude_project);
        let table = BindingTable::new(&temp.path().join("home"), config.routing.clone()).unwrap();
        let key = "claude:filename-fixture";
        let id = SessionId::from_key(key);
        table.import(serde_json::json!({"schema":1,"bindings":[{"key":key,"account":"cl-123abc","last_used":Utc::now()}]})).unwrap();
        let runtime = Runtime::new();
        runtime.attach(&table, &config);
        runtime.sessions(SessionRange::All);
        runtime.detail(&id);
        assert!(runtime.lookup_root.lock().unwrap().is_none());
        assert!(runtime.lookups.lock().unwrap().is_empty());
        runtime
            .configure_claude_project_root(Some(projects))
            .unwrap();
        let request = runtime
            .request(key, &HeaderMap::new(), None, Utc::now(), Transport::Http)
            .unwrap();
        // Even an explicitly configured scanner is never scheduled by traffic.
        assert!(runtime.lookups.lock().unwrap().is_empty());
        assert!(
            runtime
                .state
                .lock()
                .unwrap()
                .model
                .detail(&id, Utc::now())
                .unwrap()
                .session
                .label
                .is_none()
        );
        runtime.detail(&id);
        assert_eq!(runtime.lookups.lock().unwrap().len(), 1);
        *runtime.last_tick.lock().unwrap() = Instant::now() - std::time::Duration::from_secs(1);
        runtime.tick();
        assert_eq!(
            runtime.detail(&id).unwrap().session.label.unwrap().text,
            "fixture-private-folder"
        );
        drop(request);
    }
    #[test]
    fn r7_guard_drop_finishes_once_and_pacing_guard_cannot_resurrect_request() {
        let runtime = Runtime::new();
        let now = Utc::now();
        let id = SessionId::from_key("codex:guard-fixture");
        {
            let mut state = runtime.writable().unwrap();
            state
                .model
                .upsert_binding(
                    BindingGroup {
                        id: id.clone(),
                        provider: Provider::Codex,
                        account: "cx-123abc".to_owned().try_into().unwrap(),
                        first_seen_at: Some(now),
                        bound_since: Some(now),
                        last_used_at: now,
                        active: true,
                        marked_for_move: false,
                        client_kind: None,
                        restored: false,
                    },
                    now,
                )
                .unwrap();
            state
                .model
                .start(
                    &id,
                    RequestStart {
                        id: 1,
                        at: now,
                        transport: Transport::Http,
                    },
                )
                .unwrap();
        }
        let guard = RequestGuard {
            runtime: runtime.clone(),
            id: 1,
            session: id.clone(),
            move_at: None,
        };
        let pacing = guard.pacing();
        assert_eq!(
            runtime
                .detail(&id)
                .unwrap()
                .session
                .pacing_wait
                .unwrap()
                .waiting,
            1
        );
        drop(guard);
        drop(pacing);
        let detail = runtime.detail(&id).unwrap();
        assert_eq!(detail.session.inflight.requests, 0);
        assert!(detail.session.pacing_wait.is_none());
        assert_eq!(detail.recent_requests.len(), 1);
        assert_eq!(
            detail.recent_requests[0].outcome,
            RequestOutcome::ClientDrop
        );
        runtime.freeze();
        let revisions = runtime.revisions();
        runtime.pace(1, Some(now));
        runtime.account_event(
            ActivityKind::Login,
            Provider::Codex,
            Some("cx-123abc"),
            None,
            None,
        );
        assert_eq!(runtime.revisions(), revisions);
    }
}
