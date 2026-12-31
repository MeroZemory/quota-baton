//! Typed worker-to-shell notice projection. No raw core errors or upstream bodies.
use crate::{
    client::PresentationSnapshot as TraySnapshot,
    tray_icon::{
        pixels::Badge,
        signals::{self, Kind, Signal, Subject},
    },
};
use qb_tray::i18n;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    time::{Duration, SystemTime},
};

const MAX_PENDING: usize = 32;
const BALLOON_FALLBACK: Duration = Duration::from_secs(30);
/// 바뀐 '모두 한도 도달' 상태를 다시 알리기 전 최소 간격(기존 30분 디바운스와 같은 값).
const EXHAUSTED_CHANGE_GAP: Duration = Duration::from_secs(30 * 60);
/// 관측마다 흔들리는 초기화 시각을 같은 상태로 보는 허용 오차(초).
const EXHAUSTED_RESET_TOLERANCE_SECS: u64 = 120;

/// 계정 ID를 저장하지 않도록 '모두 한도 도달' 상태는 요약값으로만 기억한다.
fn exhausted_digest(state: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(state.as_bytes())[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 계정과 한도 종류는 요약값으로만 저장한다.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExhaustedMemory {
    /// 공급자별 상태 요약값(한도로 쉬는 알림 대상 계정 목록과 모델 한도 여부).
    pub digests: BTreeMap<String, String>,
    /// 공급자별로 마지막에 알린 가장 빠른 초기화 시각(유닉스 초). 모르면 넣지 않는다.
    pub resets: BTreeMap<String, i64>,
    /// 공급자별로 알릴 때의 풀 `eligible` 값. 이전 파일에는 없다.
    pub eligibles: BTreeMap<String, u64>,
    pub accounts: BTreeMap<String, LimitPeriod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExhaustedState {
    digest: String,
    reset: Option<i64>,
    /// 이 상태를 관측할 때 풀이 센 `eligible`. 같은 상태인지 판단에는 쓰지 않고,
    /// 코어 맥락이 없을 때 상태가 끝났는지 판단하는 기준으로만 쓴다. 모르면 None.
    eligible: Option<u64>,
}

pub(crate) const MAX_ACCOUNT_LIMITS: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitPeriod {
    observed: i64,
    reset: Option<i64>,
}

impl LimitPeriod {
    fn same(self, other: Self) -> bool {
        match (self.reset, other.reset) {
            (Some(a), Some(b)) => a.abs_diff(b) <= EXHAUSTED_RESET_TOLERANCE_SECS,
            (Some(a), None) => other.observed < a,
            _ => true,
        }
    }
}

/// Neither the next account nor the observation time identifies a new limit.
#[derive(Clone, Debug)]
struct AccountLimit {
    key: String,
    period: LimitPeriod,
}

fn account_digest(provider: &str, id: &str) -> String {
    exhausted_digest(&format!("{provider}:{id}"))
}

fn limit_key(owner: &str, kind: Kind, window: &str, model_limited: bool) -> String {
    let window = match window {
        "primary" => "5h",
        "secondary" => "7d",
        other => other,
    };
    let scope = exhausted_digest(&format!("{kind:?}:{model_limited}:{window}"));
    format!("{owner}{scope}")
}

impl ExhaustedState {
    /// 초기화 시각은 허용 오차 안이면 같다고 본다. 어느 한쪽이라도 모르면
    /// 시각으로는 바뀌었다고 판단할 수 없으므로 나머지 요약값만 비교한다.
    fn same(&self, other: &Self) -> bool {
        self.digest == other.digest
            && match (self.reset, other.reset) {
                (Some(a), Some(b)) => a.abs_diff(b) <= EXHAUSTED_RESET_TOLERANCE_SECS,
                _ => true,
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Account(String),
    Provider(String),
    Core,
    ResetAutomation,
}

pub struct AutomationNotice {
    pub title: &'static str,
    pub text: String,
    pub forced: bool,
}

// 마지막 인증 갱신이 같으면 반복된 무효화 보고와 since 변경은 같은 사건이다.
pub(crate) type ReloginMemory = BTreeMap<String, Option<i64>>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Relogin {
    key: String,
    refreshed: Option<i64>,
}

impl Relogin {
    fn from_account(a: &crate::client::PresentationAccount) -> Self {
        Self {
            key: account_digest(&a.provider, &a.id),
            refreshed: a
                .last_refresh_at
                .as_deref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.timestamp_millis()),
        }
    }

    fn newer_than(&self, previous: Option<i64>) -> bool {
        matches!((self.refreshed, previous), (Some(new), Some(old)) if new > old)
    }
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub target: Target,
    pub kind: Kind,
    pub title: String,
    pub text: String,
    queued_at: Duration,
    limit: Option<AccountLimit>,
    relogin: Option<Relogin>,
}

#[derive(Clone, Debug)]
pub struct Presentation {
    pub badge: Badge,
    pub tooltip: String,
}

pub struct Controller {
    debounce: signals::Debouncer,
    pending: VecDeque<Notice>,
    // A snapshot can invalidate the click target before the shell releases the icon.
    active: Option<Notice>,
    shown_at: Option<Duration>,
    presentation: Presentation,
    // 공급자별로 마지막에 실제로 표시한 '모두 한도 도달' 상태와 그 시각. 같은 상태는
    // 다시 알리지 않는다. 시각이 None이면 이전 트레이 프로세스에서 복원한 기억이다.
    exhausted_shown: HashMap<String, (ExhaustedState, Option<Duration>)>,
    // 대기열에 넣었지만 아직 표시하지 않은 상태. 표시할 때 `exhausted_shown`으로 옮긴다.
    exhausted_queued: HashMap<String, ExhaustedState>,
    // 셸에 넘겨 결과를 기다리는 '모두 한도 도달' 알림의 공급자. 셸 호출 중에는 잠금이
    // 풀려 다음 읽기가 끼어들 수 있으므로, 그 읽기는 이 알림을 대기 중인 것처럼 다룬다.
    exhausted_dispatching: Option<String>,
    // 마지막으로 저장에 성공했거나 복원한 기억. 지금 기억과 다르면 저장할 때가 된 것이다.
    exhausted_saved: ExhaustedMemory,
    account_shown: BTreeMap<String, LimitPeriod>,
    relogin_shown: ReloginMemory,
    relogin_saved: ReloginMemory,
    relogin_dispatching: Option<Relogin>,
}

/// NUL-terminated shell text with no split UTF-16 surrogate pair.
pub fn shell_text<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    let mut used = 0;
    for ch in text.chars() {
        let mut pair = [0u16; 2];
        let encoded = ch.encode_utf16(&mut pair);
        if used + encoded.len() >= N {
            break;
        }
        out[used..used + encoded.len()].copy_from_slice(encoded);
        used += encoded.len();
    }
    out
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            debounce: signals::Debouncer::default(),
            pending: VecDeque::new(),
            active: None,
            shown_at: None,
            presentation: presentation(Badge::Error, 0),
            exhausted_shown: HashMap::new(),
            exhausted_queued: HashMap::new(),
            exhausted_dispatching: None,
            exhausted_saved: ExhaustedMemory::default(),
            account_shown: BTreeMap::new(),
            relogin_shown: ReloginMemory::new(),
            relogin_saved: ReloginMemory::new(),
            relogin_dispatching: None,
        }
    }
}

fn presentation(badge: Badge, _count: usize) -> Presentation {
    Presentation {
        badge,
        tooltip: i18n::text("quota-baton · 코어에 연결할 수 없음").into_owned(),
    }
}

fn projection(snapshot: &TraySnapshot, wall: SystemTime) -> Option<qb_tray::v2::View> {
    qb_tray::v2::project(&serde_json::to_string(snapshot).ok()?, wall).ok()
}

fn target(signal: Signal<'_>) -> Target {
    if signal.kind == Kind::QuotaExhausted
        && let Subject::Account { provider, .. } = signal.subject
    {
        return Target::Provider(provider.to_owned());
    }
    match signal.subject {
        Subject::Account { id, .. } => Target::Account(id.to_owned()),
        Subject::Provider(provider) => Target::Provider(provider.to_owned()),
        Subject::Core => Target::Core,
    }
}

fn account_message(
    snapshot: &TraySnapshot,
    account: &crate::client::PresentationAccount,
    kind: Kind,
    wall: SystemTime,
) -> (String, String) {
    use qb_tray::v2_notices::AccountKind;
    let typed = match kind {
        Kind::Relogin => Some(AccountKind::Relogin),
        Kind::LinkStale => Some(AccountKind::LinkStale),
        Kind::Billing => Some(AccountKind::Billing),
        Kind::OrganisationDenied => Some(AccountKind::OrganisationDenied),
        Kind::StoreError => Some(AccountKind::StoreError),
        _ => None,
    };
    if let Some(kind) = typed
        && let Some(view) = projection(snapshot, wall)
        && let Some(message) = qb_tray::v2_notices::account_message(
            &view,
            &account.provider,
            &account.id,
            kind,
            account.has_alternative,
            wall,
        )
    {
        return message;
    }
    let (title, text) = Signal {
        subject: Subject::Core,
        kind,
    }
    .message();
    (
        i18n::text(title).into_owned(),
        i18n::text(text).into_owned(),
    )
}

fn account_alerts_allowed(account: &crate::client::PresentationAccount) -> bool {
    signals::account_alerts_allowed(
        &account.provider,
        &account.user_state,
        account.plan.as_deref(),
        account.health["kind"].as_str().unwrap_or("unknown"),
    )
}

impl Controller {
    pub fn presentation(&self) -> Presentation {
        self.presentation.clone()
    }

    pub fn unavailable(&mut self, account_count: usize) {
        self.presentation = presentation(Badge::Error, account_count);
    }

    pub fn restore_relogin(&mut self, saved: ReloginMemory) {
        self.relogin_shown.clone_from(&saved);
        self.relogin_saved = saved;
    }

    pub fn relogin_to_save(&self) -> Option<ReloginMemory> {
        (self.relogin_shown != self.relogin_saved).then(|| self.relogin_shown.clone())
    }

    pub fn relogin_saved(&mut self, saved: ReloginMemory) {
        self.relogin_saved = saved;
    }

    fn reconcile_relogin(&mut self, snapshot: &TraySnapshot) {
        if self.relogin_shown.is_empty() && self.relogin_dispatching.is_none() {
            return;
        }
        for account in &snapshot.accounts {
            let current = Relogin::from_account(account);
            // 누락, 중지, 불명확한 상태는 복구 근거가 아니다.
            let recovered = account.health["kind"] == "ready";
            if let Some(previous) = self.relogin_shown.get_mut(&current.key) {
                if recovered || current.newer_than(*previous) {
                    self.relogin_shown.remove(&current.key);
                } else if previous.is_none() {
                    *previous = current.refreshed;
                }
            }
            // 셸 응답을 기다리는 사이에 복구됐다면 늦은 성공 통지가 새 알림을 막지 않게 한다.
            if self.relogin_dispatching.as_ref().is_some_and(|old| {
                old.key == current.key && (recovered || current.newer_than(old.refreshed))
            }) {
                self.relogin_dispatching = None;
            }
        }
    }

    fn reconcile_limits(&mut self, snapshot: &TraySnapshot, wall: SystemTime) {
        let now = chrono::DateTime::<chrono::Utc>::from(wall).timestamp();
        self.account_shown
            .retain(|_, period| period.reset.is_none_or(|r| r > now));
        if self.account_shown.is_empty() {
            return;
        }
        for a in &snapshot.accounts {
            if matches!(a.user_state.as_str(), "paused" | "disabled") {
                let owner = account_digest(&a.provider, &a.id);
                self.account_shown.retain(|key, _| !key.starts_with(&owner));
                continue;
            }
            // Losing the notice (including on core restart) is not recovery.
            // Require newer positive evidence for this exact quota window.
            if a.quota_notice.is_some() || a.health["kind"] != "ready" {
                continue;
            }
            let owner = account_digest(&a.provider, &a.id);
            for w in &a.windows {
                if !w.used_pct.is_some_and(|pct| (0.0..99.0).contains(&pct)) {
                    continue;
                }
                let Some(at) = w
                    .observed_at
                    .as_ref()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                else {
                    continue;
                };
                if at.timestamp() > now {
                    continue;
                }
                for kind in [Kind::QuotaCredits, Kind::QuotaFailover] {
                    let key = limit_key(&owner, kind, &w.name, w.name.starts_with("7d_"));
                    if self
                        .account_shown
                        .get(&key)
                        .is_some_and(|p| p.observed < at.timestamp())
                    {
                        self.account_shown.remove(&key);
                    }
                }
            }
        }
    }

    pub fn snapshot(
        &mut self,
        snapshot: &TraySnapshot,
        core_ok: bool,
        _existing_attention: bool,
        account_count: usize,
        wall: SystemTime,
        elapsed: Duration,
    ) {
        for account in &snapshot.accounts {
            if !account_alerts_allowed(account) {
                self.debounce.forget_account(&account.provider, &account.id);
                self.pending
                    .retain(|n| n.target != Target::Account(account.id.clone()));
                if self
                    .active
                    .as_ref()
                    .is_some_and(|n| n.target == Target::Account(account.id.clone()))
                {
                    self.active = None;
                }
            }
        }
        if !core_ok {
            self.unavailable(account_count);
            return;
        }
        let Some(view) = projection(snapshot, wall) else {
            self.unavailable(account_count);
            return;
        };
        self.reconcile_relogin(snapshot);
        self.reconcile_limits(snapshot, wall);
        let mut found = Vec::new();
        let mut exhausted_providers = HashSet::new();
        let mut exhausted_contexts: HashMap<&str, Vec<&qb_tray::QuotaNotice>> = HashMap::new();
        let now = chrono::DateTime::<chrono::Utc>::from(wall);
        for state_warning in &snapshot.warnings {
            let warning = crate::client::TrayWarning::from(state_warning);
            let Some(observed_at) = warning.observed_at else {
                continue;
            };
            let age = now.signed_duration_since(observed_at);
            if age >= chrono::Duration::zero() && age < chrono::Duration::minutes(10) {
                let kind = match warning.kind.as_str() {
                    "move_breaker" => Some(Kind::MoveBreaker),
                    "move_reread" => Some(Kind::MoveReread),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let signal = Signal {
                        subject: Subject::Core,
                        kind,
                    };
                    let (title, text) = signal.message();
                    let (title, text) = (
                        i18n::text(title).into_owned(),
                        i18n::text(text).into_owned(),
                    );
                    // 트레이 목록, 앱 창과 같은 이름이어야 어느 계정인지 찾아갈 수 있다.
                    let account_name = |id: &str| {
                        view.sections
                            .iter()
                            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                            .find(|row| row.raw.id == id)
                            .map_or(id, |row| row.name.as_str())
                            .chars()
                            .filter(|ch| !ch.is_control())
                            .take(36)
                            .collect::<String>()
                    };
                    let detail = if kind == Kind::MoveBreaker {
                        warning
                            .move_list
                            .iter()
                            .take(6)
                            .map(|m| format!("{} → {}", account_name(&m.from), account_name(&m.to)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        warning
                            .reread_tokens
                            .map(|n| i18n::format("최근 1시간 최소 {} 토큰", &[n.to_string()]))
                            .unwrap_or_default()
                    };
                    found.push((signal, (title.to_owned(), format!("{text} {detail}"))));
                }
            }

            if age >= chrono::Duration::zero()
                && age < chrono::Duration::minutes(10)
                && let Some(signal) =
                    signals::burst_signal(Some(&warning.kind), warning.burst_new_sessions)
            {
                self.enqueue(signal, elapsed);
            }
        }
        for account in &snapshot.accounts {
            let health = &account.health;
            let cooling_current = health["until"]
                .as_str()
                .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                .is_some_and(|until| until.with_timezone(&chrono::Utc) > now);
            let health_signal = signals::account_signal(&signals::Account {
                provider: &account.provider,
                id: &account.id,
                user_state: &account.user_state,
                plan: account.plan.as_deref(),
                maintains_tokens: matches!(account.source.as_str(), "oauth" | "owned" | "adopted"),
                health_kind: health["kind"].as_str().unwrap_or("unknown"),
                health_reason: health["reason"].as_str(),
                health_scope: health["scope"].as_str(),
                cooling_current,
            });
            if account.user_state == "active"
                && !account.id.is_empty()
                && !account.provider.is_empty()
                && let Some(context) = account.quota_notice.as_ref().filter(|q| {
                    q.current_since(wall, account.last_relevant_state_at)
                        && (q.action != qb_tray::QuotaAction::Credits || account.allow_credits)
                })
                && let Some(message) = qb_tray::v2_notices::quota_message(
                    &view,
                    &account.provider,
                    &account.id,
                    context,
                    wall,
                )
            {
                let kind = match context.action {
                    qb_tray::QuotaAction::Credits => Kind::QuotaCredits,
                    qb_tray::QuotaAction::Failover => Kind::QuotaFailover,
                    qb_tray::QuotaAction::Exhausted => {
                        exhausted_providers.insert(account.provider.as_str());
                        exhausted_contexts
                            .entry(account.provider.as_str())
                            .or_default()
                            .push(context);
                        Kind::QuotaExhausted
                    }
                };
                found.push((
                    Signal {
                        subject: Subject::Account {
                            provider: &account.provider,
                            id: &account.id,
                        },
                        kind,
                    },
                    (message.title, message.text),
                ));
            }
            if let Some(signal) = health_signal.filter(|s| s.kind != Kind::Limit) {
                found.push((
                    signal,
                    account_message(snapshot, account, signal.kind, wall),
                ));
            }
        }
        for provider in ["claude", "codex"] {
            // A quota-cooled pool alone cannot tell whether C7 is holding.
            // Only the core's resolved context may turn it into an exhausted toast.
            let unresolved_quota = snapshot.accounts.iter().any(|a| {
                a.provider == provider
                    && account_alerts_allowed(a)
                    && a.health["kind"] == "cooling"
                    && a.health["reason"] == "quota"
            });
            let active = snapshot
                .accounts
                .iter()
                .filter(|a| a.provider == provider && account_alerts_allowed(a))
                .count() as u64;
            if !exhausted_providers.contains(provider)
                && !unresolved_quota
                && let Some(eligible) = snapshot
                    .pools
                    .as_ref()
                    .and_then(|pools| pools.get(provider))
                    .and_then(Option::as_ref)
                    .and_then(|pool| pool.eligible)
                && let Some(signal) = signals::pool_signal(&signals::Pool {
                    provider,
                    active,
                    eligible,
                })
            {
                let (title, text) = signal.message();
                let (title, text) = (
                    i18n::text(title).into_owned(),
                    i18n::text(text).into_owned(),
                );
                found.push((
                    signal,
                    (
                        format!("{} · {title}", qb_tray::provider_name(provider)),
                        text,
                    ),
                ));
            }
        }
        // Final subject guard also covers manually constructed and future kinds.
        found.retain(|(signal, _)| match signal.subject {
            Subject::Account { provider, id } => snapshot
                .accounts
                .iter()
                .any(|a| a.provider == provider && a.id == id && account_alerts_allowed(a)),
            _ => true,
        });
        self.presentation = Presentation {
            badge: match view.badge {
                qb_tray::v2::Badge::Normal => Badge::Normal,
                qb_tray::v2::Badge::Attention => Badge::Attention,
            },
            tooltip: view.tray_tooltip,
        };
        let current: HashSet<_> = found
            .iter()
            .map(|(signal, _)| (target(*signal), signal.kind))
            .collect();
        self.pending.retain(|notice| {
            elapsed
                .checked_sub(notice.queued_at)
                .is_none_or(|age| age < Duration::from_secs(600))
                && (notice.target == Target::Core
                    || current.contains(&(notice.target.clone(), notice.kind)))
        });
        if self.active.as_ref().is_some_and(|notice| {
            !matches!(notice.target, Target::Core | Target::ResetAutomation)
                && !current.contains(&(notice.target.clone(), notice.kind))
        }) {
            self.active = None;
        }
        // '모두 한도 도달'은 공급자 단위 알림이다. 30분 디바운스(계정별 키)만으로는
        // 같은 상태가 30분마다, 계정 수만큼 반복된다. 상태가 바뀌거나 끝났을 때만 다시 알린다.
        let mut exhausted_state: HashMap<&str, ExhaustedState> = HashMap::new();
        for provider in ["claude", "codex"] {
            let mut limited: Vec<&str> = snapshot
                .accounts
                .iter()
                .filter(|a| {
                    a.provider == provider
                        && account_alerts_allowed(a)
                        && a.health["kind"] == "cooling"
                        && a.health["reason"] == "quota"
                })
                .map(|a| a.id.as_str())
                .collect();
            limited.sort_unstable();
            let eligible = snapshot
                .pools
                .as_ref()
                .and_then(|pools| pools.get(provider))
                .and_then(Option::as_ref)
                .and_then(|pool| pool.eligible)
                .unwrap_or(0);
            match exhausted_contexts.get(provider) {
                // 코어는 예약분, 모델 권한, drain 등으로 쓸 수 없는 계정을 빼고 판단하고,
                // 쓸 수 있는 계정이 생기면 이 맥락을 스스로 지운다. 풀의 `eligible`은
                // 건강 상태만 세므로 맥락이 있는 동안에는 상태가 끝났다는 근거가 아니다.
                Some(contexts) => {
                    let reset = contexts
                        .iter()
                        .filter_map(|c| c.reset_at)
                        .min()
                        .map(|r| r.timestamp());
                    let model_limited = contexts.iter().any(|c| c.model_limited);
                    // 가장 빠른 계정 이름은 초기화 시각이 거의 같을 때 흔들리므로 넣지 않는다.
                    // 초기화 시각은 요약값 밖에서 허용 오차로 비교한다.
                    exhausted_state.insert(
                        provider,
                        ExhaustedState {
                            digest: exhausted_digest(&format!("{limited:?}|{model_limited}")),
                            reset,
                            eligible: Some(eligible),
                        },
                    );
                }
                // 한도로 쉬는 알림 대상 계정이 없으면 상태가 끝난 것이다.
                None if limited.is_empty() => {
                    self.exhausted_shown.remove(provider);
                    self.exhausted_queued.remove(provider);
                }
                // 코어의 맥락은 코어 재시작이나 계정 상태 변경으로도 사라진다. 그것만으로는
                // 끝난 것이 아니다. 알릴 때와 비교해 한도 계정 목록이 바뀌었거나 풀의
                // `eligible`이 늘었을 때만 끝난 것으로 본다. 예약분 등으로 코어가 쓰지 않는
                // 계정 때문에 `eligible`이 처음부터 0보다 큰 경우도 같은 상태로 남는다.
                None => {
                    let same_set = |state: &ExhaustedState| {
                        [false, true].iter().any(|model_limited| {
                            state.digest
                                == exhausted_digest(&format!("{limited:?}|{model_limited}"))
                        })
                    };
                    let ended = |state: &ExhaustedState| {
                        !same_set(state) || eligible > state.eligible.unwrap_or(0)
                    };
                    if self
                        .exhausted_shown
                        .get(provider)
                        .is_some_and(|(state, _)| ended(state))
                    {
                        self.exhausted_shown.remove(provider);
                    }
                    if self.exhausted_queued.get(provider).is_some_and(ended) {
                        self.exhausted_queued.remove(provider);
                    }
                }
            }
        }
        for (signal, message) in found {
            if signal.kind == Kind::Relogin
                && let Subject::Account { provider, id } = signal.subject
                && let Some(account) = snapshot
                    .accounts
                    .iter()
                    .find(|a| a.provider == provider && a.id == id)
            {
                let event = Relogin::from_account(account);
                if !self.relogin_shown.contains_key(&event.key)
                    && self
                        .relogin_dispatching
                        .as_ref()
                        .is_none_or(|e| e.key != event.key)
                {
                    self.enqueue_message(signal, message, elapsed, false, None, Some(event));
                }
                continue;
            }
            if signal.kind == Kind::QuotaExhausted
                && let Subject::Account { provider, .. } = signal.subject
                && let Some(state) = exhausted_state.get(provider)
            {
                // 공급자 단위로만 판단한다. 계정별 디바운스 키를 쓰면 한도에 걸린
                // 계정 수만큼 같은 알림이 따로 풀린다.
                let queued = self.pending.iter().any(|n| {
                    n.kind == Kind::QuotaExhausted && n.target == Target::Provider(provider.into())
                });
                let in_flight = self.exhausted_dispatching.as_deref() == Some(provider);
                if queued || in_flight {
                    // 아직 보이지 않은 알림은 최신 내용으로만 바꾼다. 셸에 넘긴 알림은
                    // 다시 넣지 않는다. 셸이 거절하면 다음 읽기에서 다시 넣는다.
                    if queued {
                        self.enqueue_message(signal, message, elapsed, false, None, None);
                    }
                    self.exhausted_queued
                        .insert(provider.to_owned(), state.clone());
                    continue;
                }
                let due = match self.exhausted_shown.get(provider) {
                    None => true,
                    Some((shown, _)) if shown.same(state) => false,
                    // 시계가 뒤로 가면 알리지 않는다(기존 디바운스와 같은 방향).
                    // 복원한 기억과 다른 상태는 이 프로세스에서 아직 알리지 않았다.
                    Some((_, None)) => true,
                    Some((_, Some(at))) => elapsed
                        .checked_sub(*at)
                        .is_some_and(|age| age >= EXHAUSTED_CHANGE_GAP),
                };
                // '알렸다'는 실제로 표시할 때(`dispatch`) 확정한다. 표시 전에 버려진
                // 알림은 다음 읽기에서 다시 대기열에 들어간다.
                if due && self.enqueue_message(signal, message, elapsed, false, None, None) {
                    self.exhausted_queued
                        .insert(provider.to_owned(), state.clone());
                }
                continue;
            }
            if matches!(signal.kind, Kind::QuotaFailover | Kind::QuotaCredits)
                && let Subject::Account { provider, id } = signal.subject
                && let Some(q) = snapshot
                    .accounts
                    .iter()
                    .find(|a| a.provider == provider && a.id == id)
                    .and_then(|a| a.quota_notice.as_ref())
            {
                let key = limit_key(
                    &account_digest(provider, id),
                    signal.kind,
                    q.window.as_deref().unwrap_or_default(),
                    q.model_limited,
                );
                let period = LimitPeriod {
                    observed: q.observed_at.timestamp(),
                    reset: q.reset_at.map(|r| r.timestamp()),
                };
                if let Some(previous) = self.account_shown.get_mut(&key)
                    && previous.same(period)
                {
                    // Learn an initially missing reset without moving a known one on every poll.
                    previous.reset = previous.reset.or(period.reset);
                    self.pending
                        .retain(|n| n.target != target(signal) || n.kind != signal.kind);
                    continue;
                }
                if self
                    .active
                    .as_ref()
                    .and_then(|n| n.limit.as_ref())
                    .is_some_and(|l| l.key == key && l.period.same(period))
                {
                    continue;
                }
                self.enqueue_message(
                    signal,
                    message,
                    elapsed,
                    false,
                    Some(AccountLimit { key, period }),
                    None,
                );
                continue;
            }
            self.enqueue_message(signal, message, elapsed, true, None, None);
        }
    }

    pub fn burst(&mut self, observed: u64, elapsed: Duration) {
        if let Some(signal) = signals::burst_signal(Some("burst"), Some(observed)) {
            self.enqueue(signal, elapsed);
        }
    }

    pub fn restarted(&mut self, elapsed: Duration) {
        self.enqueue(
            Signal {
                subject: Subject::Core,
                kind: Kind::CoreRestart,
            },
            elapsed,
        );
    }

    fn enqueue(&mut self, signal: Signal<'_>, elapsed: Duration) {
        let (title, text) = signal.message();
        let (title, text) = (
            i18n::text(title).into_owned(),
            i18n::text(text).into_owned(),
        );
        self.enqueue_message(signal, (title, text), elapsed, true, None, None);
    }

    /// 트레이를 다시 띄워도 같은 한도 도달을 또 알리지 않도록 이전 기억을 넣는다.
    /// 이 프로세스가 이미 판단한 공급자는 덮어쓰지 않는다.
    pub fn restore_exhausted(&mut self, memory: ExhaustedMemory) {
        for (provider, digest) in &memory.digests {
            self.exhausted_shown
                .entry(provider.clone())
                .or_insert_with(|| {
                    (
                        ExhaustedState {
                            digest: digest.clone(),
                            reset: memory.resets.get(provider).copied(),
                            eligible: memory.eligibles.get(provider).copied(),
                        },
                        None,
                    )
                });
        }
        self.account_shown.clone_from(&memory.accounts);
        self.exhausted_saved = memory;
    }

    fn exhausted_memory(&self) -> ExhaustedMemory {
        let mut memory = ExhaustedMemory {
            accounts: self.account_shown.clone(),
            ..Default::default()
        };
        for (provider, (state, _)) in &self.exhausted_shown {
            memory
                .digests
                .insert(provider.clone(), state.digest.clone());
            if let Some(reset) = state.reset {
                memory.resets.insert(provider.clone(), reset);
            }
            if let Some(eligible) = state.eligible {
                memory.eligibles.insert(provider.clone(), eligible);
            }
        }
        memory
    }

    /// 마지막 저장 뒤 기억이 바뀌었으면 저장할 내용을 돌려준다. 저장에 성공했을 때만
    /// `exhausted_memory_saved`로 알린다. 실패하면 다음 읽기에서 다시 돌려준다.
    pub fn exhausted_memory_to_save(&self) -> Option<ExhaustedMemory> {
        let current = self.exhausted_memory();
        (current != self.exhausted_saved).then_some(current)
    }

    pub fn exhausted_memory_saved(&mut self, memory: ExhaustedMemory) {
        self.exhausted_saved = memory;
    }

    fn enqueue_message(
        &mut self,
        signal: Signal<'_>,
        (title, text): (String, String),
        elapsed: Duration,
        throttled: bool,
        limit: Option<AccountLimit>,
        relogin: Option<Relogin>,
    ) -> bool {
        let notice_target = target(signal);
        if let Some(pending) = self
            .pending
            .iter_mut()
            .find(|pending| pending.target == notice_target && pending.kind == signal.kind)
        {
            pending.limit = limit;
            pending.relogin = relogin;
            // Debounce governs delivery, not the truth of a still-queued message.
            if pending.title != title || pending.text != text {
                pending.title = title;
                pending.text = text;
                pending.queued_at = elapsed;
            }
            return false;
        }
        if self.pending.len() >= MAX_PENDING || (throttled && !self.debounce.allow(signal, elapsed))
        {
            return false;
        }
        self.pending.push_back(Notice {
            target: notice_target,
            kind: signal.kind,
            title,
            text,
            queued_at: elapsed,
            limit,
            relogin,
        });
        true
    }

    /// The shell identifies callbacks by icon only. Take a time-sensitive reminder
    /// from its monitor only when the icon is free, so it can recheck eligibility.
    pub fn dispatch(
        &mut self,
        elapsed: Duration,
        take_automation: impl FnOnce() -> Option<AutomationNotice>,
    ) -> Option<Notice> {
        if self.shown_at.is_some_and(|at| {
            elapsed
                .checked_sub(at)
                .is_none_or(|age| age < BALLOON_FALLBACK)
        }) {
            return None;
        }
        self.finish();
        let notice = if let Some(automation) = take_automation() {
            Notice {
                target: Target::ResetAutomation,
                kind: if automation.forced {
                    Kind::StoreError
                } else {
                    Kind::QuotaCredits
                },
                title: automation.title.to_owned(),
                text: automation.text,
                queued_at: elapsed,
                limit: None,
                relogin: None,
            }
        } else {
            // The independent automation monitor can still report a safety stop
            // when the ordinary account snapshot is unavailable.
            if self.presentation.badge == Badge::Error {
                return None;
            }
            self.pending.retain(|notice| {
                elapsed
                    .checked_sub(notice.queued_at)
                    .is_none_or(|age| age < Duration::from_secs(600))
            });
            self.pending.pop_front()?
        };
        self.exhausted_dispatching = match &notice.target {
            Target::Provider(provider) if notice.kind == Kind::QuotaExhausted => {
                Some(provider.clone())
            }
            _ => None,
        };
        self.relogin_dispatching.clone_from(&notice.relogin);
        self.active = Some(notice.clone());
        self.shown_at = Some(elapsed);
        Some(notice)
    }

    /// 셸이 풍선 표시 요청을 받아들였을 때만 부른다. 한도 도달은 이때 알린 것으로
    /// 확정한다. 셸이 거절하면 `finish`만 부르므로 대기 상태가 남아 다음 읽기에서 다시 넣는다.
    pub fn shown(&mut self, notice: &Notice, elapsed: Duration) {
        self.exhausted_dispatching = None;
        if let Some(event) = self.relogin_dispatching.take()
            && notice.relogin.as_ref() == Some(&event)
        {
            if self.relogin_shown.len() >= MAX_ACCOUNT_LIMITS {
                self.relogin_shown.pop_first();
            }
            self.relogin_shown.insert(event.key, event.refreshed);
        }
        if let Some(limit) = &notice.limit {
            if self.account_shown.len() >= MAX_ACCOUNT_LIMITS
                && !self.account_shown.contains_key(&limit.key)
                && let Some((oldest, _)) = self.account_shown.iter().min_by_key(|(_, p)| p.observed)
            {
                self.account_shown.remove(&oldest.clone());
            }
            // While Windows was handling this notification, a context gap could
            // invalidate the click target and a later read could queue it again.
            self.pending.retain(|n| {
                !n.limit.as_ref().is_some_and(|queued| {
                    queued.key == limit.key && queued.period.same(limit.period)
                })
            });
            self.account_shown.insert(limit.key.clone(), limit.period);
        }
        if notice.kind == Kind::QuotaExhausted
            && let Target::Provider(provider) = &notice.target
            && let Some(state) = self.exhausted_queued.remove(provider)
        {
            self.exhausted_shown
                .insert(provider.clone(), (state, Some(elapsed)));
        }
    }

    /// 셸이 표시에 성공한 경우를 흉내 낸다.
    #[cfg(test)]
    fn next(&mut self, elapsed: Duration) -> Option<Notice> {
        let notice = self.dispatch(elapsed, || None)?;
        self.shown(&notice, elapsed);
        Some(notice)
    }

    pub fn finish(&mut self) -> Option<Target> {
        self.exhausted_dispatching = None;
        self.relogin_dispatching = None;
        self.shown_at = None;
        self.active.take().map(|n| n.target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn quota_snapshot(action: &str) -> TraySnapshot {
        serde_json::from_value(json!({"accounts":[{"id":"a","provider":"codex","email":"acct-alpha@example.test",
            "user_state":"active","health":{"kind":"ready"}, "allow_credits":true,
            "quota_notice":{"window":"7d","reset_at":"2099-01-01T00:00:00Z","action":action,
            "next_account":"b","earliest_account":"b","observed_at":"2026-01-01T00:00:00Z"}},
            {"id":"b","provider":"codex","email":"hello.sample-acct@example.test","user_state":"active","health":{"kind":"ready"}}],
            "pools":{"codex":{"eligible":0}}})).unwrap()
    }

    // 2026-12-17 실제 상태를 줄인 픽스처: 활성 Codex 계정 둘이 모두 한도로 쉬고,
    // 코어는 거절된 요청마다 그 계정에 '모두 한도 도달' 맥락을 붙여 계속 보낸다.
    fn exhausted_pool(contexts: &[&str]) -> TraySnapshot {
        let account = |id: &str, email: &str| {
            let mut a = json!({"id":id,"provider":"codex","email":email,"user_state":"active",
                "health":{"kind":"cooling","reason":"quota","scope":"account",
                    "until":"2099-01-01T00:00:00Z"}});
            if contexts.contains(&id) {
                a["quota_notice"] = json!({"window":"7d","reset_at":"2099-01-01T00:00:00Z",
                    "action":"exhausted","next_account":null,"earliest_account":"a",
                    "observed_at":"2026-01-01T00:00:00Z"});
            }
            a
        };
        serde_json::from_value(json!({"accounts":[account("a","first@example.test"),
            account("b","second@example.test")],"pools":{"codex":{"eligible":0}}}))
        .unwrap()
    }

    /// 0초부터 `until`초까지 10초마다 같은 스냅샷을 읽고, 뜬 알림 수를 센다.
    fn shown_over(c: &mut Controller, s: &TraySnapshot, from: u64, until: u64) -> usize {
        let mut shown = 0;
        for t in (from..=until).step_by(10) {
            observe(c, s, t);
            if let Some(notice) = c.next(Duration::from_secs(t)) {
                assert_eq!(notice.kind, Kind::QuotaExhausted);
                shown += 1;
                c.finish();
            }
        }
        shown
    }

    /// 코어가 쓰지 않는 ready 계정이 있으면 풀 `eligible`은 0이 아니어도 코어는
    /// '모두 한도 도달' 맥락을 보낸다. 그래도 같은 상태는 한 번만 알린다.
    fn exhausted_with_excluded_ready(
        extra: serde_json::Value,
        model: Option<&str>,
    ) -> TraySnapshot {
        let health = match model {
            Some(model) => {
                json!({"kind":"cooling","reason":"quota","scope":format!("model:{model}"),
                "until":"2099-01-01T00:00:00Z"})
            }
            None => json!({"kind":"cooling","reason":"quota","scope":"account",
                "until":"2099-01-01T00:00:00Z"}),
        };
        let limited = |id: &str| {
            json!({"id":id,"provider":"codex","email":format!("{id}@example.test"),
                "user_state":"active","health":health,
                "quota_notice":{"window":"7d","reset_at":"2099-01-01T00:00:00Z",
                    "action":"exhausted","next_account":null,"earliest_account":"a",
                    "model_limited":model.is_some(),"observed_at":"2026-01-01T00:00:00Z"}})
        };
        let mut ready = json!({"id":"c","provider":"codex","email":"c@example.test",
            "user_state":"active","health":{"kind":"ready"}});
        for (key, value) in extra.as_object().unwrap() {
            ready[key] = value.clone();
        }
        serde_json::from_value(json!({"accounts":[limited("a"),limited("b"),ready],
            "pools":{"codex":{"eligible":1}}}))
        .unwrap()
    }

    #[test]
    fn exhausted_once_when_the_pool_counts_an_account_the_core_does_not_use() {
        for (case, extra, model) in [
            (
                "reserve-held",
                json!({"reserve_7d":20,"reserve_blocked":true}),
                None,
            ),
            ("model not entitled", json!({}), Some("gpt-synthetic")),
            ("draining", json!({"drain":true}), None),
        ] {
            let s = exhausted_with_excluded_ready(extra, model);
            let mut c = Controller::default();
            assert_eq!(shown_over(&mut c, &s, 0, 7_200), 1, "{case}");
        }
    }

    fn without_context(s: &TraySnapshot) -> TraySnapshot {
        let mut gap = s.clone();
        for a in &mut gap.accounts {
            a.quota_notice = None;
        }
        gap
    }

    /// 10초마다 `pick(t)`가 고른 스냅샷을 읽고, 표시에 성공한 알림 수를 센다.
    fn shown_with(
        c: &mut Controller,
        from: u64,
        until: u64,
        pick: impl Fn(u64) -> TraySnapshot,
    ) -> usize {
        let mut shown = 0;
        for t in (from..=until).step_by(10) {
            observe(c, &pick(t), t);
            if let Some(notice) = c.next(Duration::from_secs(t)) {
                assert_eq!(notice.kind, Kind::QuotaExhausted);
                shown += 1;
                c.finish();
            }
        }
        shown
    }

    /// 코어 재시작 등으로 맥락이 빠져도 풀이 그대로면(예약분에 걸린 ready 계정 때문에
    /// `eligible`=1) 같은 상태다. 한도 계정이 회복되면 끝나고, 다음 소진은 바로 알린다.
    #[test]
    fn exhausted_context_gap_with_unchanged_pool_is_not_announced_again() {
        let s =
            exhausted_with_excluded_ready(json!({"reserve_7d":20,"reserve_blocked":true}), None);
        let gap = without_context(&s);
        let mut c = Controller::default();
        let in_gap = |t: u64| (600..1_800).contains(&t) || (3_600..5_400).contains(&t);
        let count = shown_with(&mut c, 0, 7_200, |t| {
            if in_gap(t) { gap.clone() } else { s.clone() }
        });
        assert_eq!(count, 1, "one toast across two hours with context gaps");
        let saved = c
            .exhausted_memory_to_save()
            .expect("announced state is saved");
        assert!(saved.digests.contains_key("codex"));
        c.exhausted_memory_saved(saved);
        // 실제로 끝남: 한도 계정 a가 회복되어 목록이 바뀌고 eligible이 늘었다.
        let mut recovered = gap.clone();
        recovered.accounts[0].health = json!({"kind":"ready"});
        if let Some(Some(pool)) = recovered.pools.as_mut().map(|p| &mut p.codex) {
            pool.eligible = Some(2);
        }
        observe(&mut c, &recovered, 7_210);
        let memory = c
            .exhausted_memory_to_save()
            .expect("cleared memory is saved");
        assert!(!memory.digests.contains_key("codex"));
        // 다시 소진되면 30분을 기다리지 않고 바로 알린다.
        observe(&mut c, &s, 7_220);
        assert_eq!(
            c.next(Duration::from_secs(7_220)).map(|n| n.kind),
            Some(Kind::QuotaExhausted)
        );
    }

    /// 맥락이 빠진 사이 풀의 `eligible`이 알릴 때보다 늘었으면 상태가 끝난 것이다.
    #[test]
    fn exhausted_context_gap_where_eligible_grew_ends_the_state() {
        let s =
            exhausted_with_excluded_ready(json!({"reserve_7d":20,"reserve_blocked":true}), None);
        let mut grown = without_context(&s);
        if let Some(Some(pool)) = grown.pools.as_mut().map(|p| &mut p.codex) {
            pool.eligible = Some(2);
        }
        let mut c = Controller::default();
        let count = shown_with(&mut c, 0, 7_200, |t| {
            if (600..1_800).contains(&t) {
                grown.clone()
            } else {
                s.clone()
            }
        });
        assert_eq!(count, 2);
    }

    /// 셸이 풍선 표시를 거절하면 알린 것이 아니다. 다음 읽기에서 다시 대기열에 넣는다.
    #[test]
    fn exhausted_toast_refused_by_shell_is_requeued_and_not_remembered() {
        let s = exhausted_pool(&["a", "b"]);
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        let refused = c.dispatch(Duration::ZERO, || None);
        assert_eq!(refused.map(|n| n.kind), Some(Kind::QuotaExhausted));
        c.finish();
        assert!(
            c.exhausted_memory_to_save().is_none(),
            "not shown, not remembered"
        );
        observe(&mut c, &s, 10);
        assert_eq!(
            c.next(Duration::from_secs(10)).map(|n| n.kind),
            Some(Kind::QuotaExhausted)
        );
        c.finish();
        assert!(c.exhausted_memory_to_save().is_some());
        assert_eq!(shown_over(&mut c, &s, 20, 7_200), 0);
    }

    /// 셸 호출 중에는 잠금이 풀려 있어 다음 읽기가 끼어들 수 있다. 표시 중인 알림을
    /// 그 읽기가 다시 대기열에 넣으면 같은 '모두 한도 도달'이 두 번 보인다.
    #[test]
    fn exhausted_reread_while_the_shell_call_is_in_flight_never_queues_it_again() {
        let s = exhausted_pool(&["a", "b"]);
        let exhausted_pending = |c: &Controller| {
            c.pending
                .iter()
                .filter(|n| n.kind == Kind::QuotaExhausted)
                .count()
        };

        // 셸이 표시에 성공한다: 모두 합쳐 한 번만 보인다.
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        let notice = c.dispatch(Duration::ZERO, || None).expect("queued");
        assert_eq!(notice.kind, Kind::QuotaExhausted);
        observe(&mut c, &s, 5);
        assert_eq!(exhausted_pending(&c), 0, "in flight, not queued again");
        c.shown(&notice, Duration::from_secs(5));
        c.finish();
        assert!(c.exhausted_memory_to_save().is_some());
        assert_eq!(shown_over(&mut c, &s, 10, 7_200), 0);

        // 셸이 거절한다: 다음 읽기에서 한 번만 다시 넣고, 한 번 보인다.
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        let refused = c.dispatch(Duration::ZERO, || None).expect("queued");
        assert_eq!(refused.kind, Kind::QuotaExhausted);
        observe(&mut c, &s, 5);
        assert_eq!(exhausted_pending(&c), 0, "in flight, not queued again");
        c.finish();
        assert!(c.exhausted_memory_to_save().is_none());
        observe(&mut c, &s, 10);
        assert_eq!(exhausted_pending(&c), 1, "re-queued once after refusal");
        observe(&mut c, &s, 15);
        assert_eq!(exhausted_pending(&c), 1);
        assert_eq!(shown_over(&mut c, &s, 20, 7_200), 1);
    }

    #[test]
    fn exhausted_toast_dropped_before_display_is_shown_on_next_reread() {
        let s = exhausted_pool(&["a", "b"]);
        let mut gap = s.clone();
        for a in &mut gap.accounts {
            a.quota_notice = None;
        }
        let mut c = Controller::default();
        // 대기열에 들어갔지만 아직 표시되지 않았다. 아직 알린 것이 아니므로 저장하지 않는다.
        observe(&mut c, &s, 0);
        assert!(c.exhausted_memory_to_save().is_none());
        // 다음 읽기에서 맥락이 잠시 빠져 대기 알림이 버려진다.
        observe(&mut c, &gap, 10);
        assert!(c.next(Duration::from_secs(10)).is_none());
        // 맥락이 돌아오면 한 번 알린다.
        observe(&mut c, &s, 20);
        assert_eq!(
            c.next(Duration::from_secs(20)).map(|n| n.kind),
            Some(Kind::QuotaExhausted)
        );
        c.finish();
        assert_eq!(shown_over(&mut c, &s, 30, 7_200), 0);
    }

    #[test]
    fn exhausted_reset_jitter_across_a_minute_boundary_is_the_same_state() {
        let set = |s: &mut TraySnapshot, at: &str| {
            for a in &mut s.accounts {
                a.quota_notice.as_mut().unwrap().reset_at = Some(at.parse().unwrap());
            }
        };
        let mut c = Controller::default();
        let mut s = exhausted_pool(&["a", "b"]);
        set(&mut s, "2099-01-01T12:00:59Z");
        assert_eq!(shown_over(&mut c, &s, 0, 0), 1);
        let mut shown = 0;
        for (i, t) in (10..=7_200).step_by(10).enumerate() {
            set(
                &mut s,
                [
                    "2099-01-01T12:01:00Z",
                    "2099-01-01T12:00:58Z",
                    "2099-01-01T12:02:59Z",
                ][i % 3],
            );
            shown += shown_over(&mut c, &s, t, t);
        }
        assert_eq!(shown, 0, "jitter within 120 s is the same state");
        // 마지막으로 알린 시각에서 120초를 넘게 바뀌면 새 상태다(30분 간격은 그대로).
        set(&mut s, "2099-01-01T12:03:00Z");
        assert_eq!(shown_over(&mut c, &s, 7_210, 7_210 + 3_600), 1);
    }

    #[test]
    fn failed_notice_memory_save_is_retried_on_the_next_read() {
        let s = exhausted_pool(&["a"]);
        let mut c = Controller::default();
        assert_eq!(shown_over(&mut c, &s, 0, 0), 1);
        assert!(c.exhausted_memory_to_save().is_some());
        // 저장이 확인되지 않았으면 다음 읽기에서 다시 저장을 요청한다.
        observe(&mut c, &s, 10);
        let memory = c
            .exhausted_memory_to_save()
            .expect("unsaved memory is offered again");
        c.exhausted_memory_saved(memory);
        observe(&mut c, &s, 20);
        assert!(c.exhausted_memory_to_save().is_none());
    }

    #[test]
    fn exhausted_toast_once_across_two_hours_of_rereads() {
        for limited in [&["a"][..], &["a", "b"]] {
            let mut c = Controller::default();
            assert_eq!(
                shown_over(&mut c, &exhausted_pool(limited), 0, 7_200),
                1,
                "{limited:?}"
            );
        }
    }

    #[test]
    fn exhausted_reset_jitter_within_a_minute_is_the_same_state() {
        let mut c = Controller::default();
        let mut s = exhausted_pool(&["a", "b"]);
        assert_eq!(shown_over(&mut c, &s, 0, 0), 1);
        for a in &mut s.accounts {
            a.quota_notice.as_mut().unwrap().reset_at =
                Some("2099-01-01T00:00:07Z".parse().unwrap());
        }
        assert_eq!(shown_over(&mut c, &s, 10, 7_200), 0);
    }

    #[test]
    fn exhausted_earliest_reset_change_shows_exactly_one_new_toast() {
        let mut c = Controller::default();
        let mut s = exhausted_pool(&["a", "b"]);
        assert_eq!(shown_over(&mut c, &s, 0, 1_000), 1);
        for a in &mut s.accounts {
            a.quota_notice.as_mut().unwrap().reset_at =
                Some("2098-06-01T00:00:00Z".parse().unwrap());
        }
        assert_eq!(shown_over(&mut c, &s, 1_010, 9_000), 1);
    }

    #[test]
    fn exhausted_state_survives_tray_restart() {
        let s = exhausted_pool(&["a", "b"]);
        let mut first = Controller::default();
        assert_eq!(shown_over(&mut first, &s, 0, 30), 1);
        let memory = first
            .exhausted_memory_to_save()
            .expect("announced state is saved");
        assert_eq!(memory.digests.len(), 1);
        // Only an opaque digest and the reset time are kept, never account IDs or e-mail addresses.
        assert_eq!(memory.digests["codex"].len(), 32);
        assert!(
            memory.digests["codex"]
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        );
        assert_eq!(
            memory.resets["codex"],
            "2099-01-01T00:00:00Z"
                .parse::<chrono::DateTime<chrono::Utc>>()
                .unwrap()
                .timestamp()
        );
        first.exhausted_memory_saved(memory.clone());
        assert!(
            first.exhausted_memory_to_save().is_none(),
            "unchanged memory is not rewritten"
        );

        // Unchanged state after restart: no toast.
        let mut restarted = Controller::default();
        restarted.restore_exhausted(memory.clone());
        assert_eq!(shown_over(&mut restarted, &s, 0, 7_200), 0);
        assert!(restarted.exhausted_memory_to_save().is_none());
        // Reset jitter within the tolerance after restart is the same state.
        let mut jitter = s.clone();
        for a in &mut jitter.accounts {
            a.quota_notice.as_mut().unwrap().reset_at =
                Some("2099-01-01T00:01:30Z".parse().unwrap());
        }
        let mut restarted = Controller::default();
        restarted.restore_exhausted(memory.clone());
        assert_eq!(shown_over(&mut restarted, &jitter, 0, 7_200), 0);

        // Changed state after restart: one toast.
        let mut changed = s.clone();
        for a in &mut changed.accounts {
            a.quota_notice.as_mut().unwrap().reset_at =
                Some("2098-06-01T00:00:00Z".parse().unwrap());
        }
        let mut restarted = Controller::default();
        restarted.restore_exhausted(memory.clone());
        assert_eq!(shown_over(&mut restarted, &changed, 0, 7_200), 1);

        // A state that ended before the restart is forgotten, so it shows again.
        let mut ready = s.clone();
        for a in &mut ready.accounts {
            a.quota_notice = None;
            a.health = json!({"kind":"ready"});
        }
        ready
            .pools
            .as_mut()
            .unwrap()
            .codex
            .as_mut()
            .unwrap()
            .eligible = Some(2);
        observe(&mut first, &ready, 40);
        let cleared = first
            .exhausted_memory_to_save()
            .expect("cleared state is saved");
        assert_eq!(cleared, ExhaustedMemory::default());
        let mut restarted = Controller::default();
        restarted.restore_exhausted(cleared);
        assert_eq!(shown_over(&mut restarted, &s, 0, 30), 1);
    }

    #[test]
    fn rca_exhausted_toast_is_not_repeated_after_the_debounce_window() {
        // 맥락이 한 계정에만 있어도 30분 디바운스가 끝나면 같은 알림이 다시 뜬다.
        let s = exhausted_pool(&["a"]);
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::QuotaExhausted);
        c.finish();
        // 트레이는 10초마다 같은 스냅샷을 다시 읽는다.
        for t in [10, 1_810, 3_610, 86_400] {
            observe(&mut c, &s, t);
            assert!(c.next(Duration::from_secs(t)).is_none(), "repeated at {t}s");
        }
    }

    #[test]
    fn rca_two_exhausted_accounts_do_not_release_the_provider_toast_separately() {
        // 공급자 알림 하나를 계정별 디바운스 키로 막으면, 두 번째 계정 키가 10초 뒤 따로 풀린다.
        let s = exhausted_pool(&["a", "b"]);
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::QuotaExhausted);
        c.finish();
        for t in [10, 20, 1_810, 1_820] {
            observe(&mut c, &s, t);
            assert!(c.next(Duration::from_secs(t)).is_none(), "repeated at {t}s");
        }
        // 두 번째 계정의 맥락이 나중에 생겨도 같은 상태다.
        let mut late = Controller::default();
        observe(&mut late, &exhausted_pool(&["a"]), 0);
        assert!(late.next(Duration::ZERO).is_some());
        late.finish();
        observe(&mut late, &s, 600);
        assert!(late.next(Duration::from_secs(600)).is_none());
    }

    #[test]
    fn rca_exhausted_toast_rearms_on_a_changed_state_or_after_it_ends() {
        let mut c = Controller::default();
        let mut s = exhausted_pool(&["a", "b"]);
        observe(&mut c, &s, 0);
        assert!(c.next(Duration::ZERO).is_some());
        c.finish();
        // 가장 빠른 초기화 시각이 바뀌면 새 상태다. 다만 30분 안에는 다시 띄우지 않는다.
        for a in &mut s.accounts {
            a.quota_notice.as_mut().unwrap().reset_at =
                Some("2098-01-01T00:00:00Z".parse().unwrap());
        }
        observe(&mut c, &s, 60);
        assert!(c.next(Duration::from_secs(60)).is_none());
        observe(&mut c, &s, 1_810);
        assert_eq!(
            c.next(Duration::from_secs(1_810)).unwrap().kind,
            Kind::QuotaExhausted
        );
        c.finish();
        observe(&mut c, &s, 3_620);
        assert!(c.next(Duration::from_secs(3_620)).is_none());
        // 코어 재시작 등으로 맥락만 잠시 빠졌다 돌아온 것은 같은 상태다.
        let mut gap = s.clone();
        for a in &mut gap.accounts {
            a.quota_notice = None;
        }
        observe(&mut c, &gap, 3_630);
        observe(&mut c, &s, 5_500);
        assert!(c.next(Duration::from_secs(5_500)).is_none());
        // 한 계정이 풀려 상태가 끝난 뒤 다시 모두 소진되면 한 번 알린다.
        let mut ready = gap.clone();
        ready.accounts[0].health = json!({"kind":"ready"});
        ready
            .pools
            .as_mut()
            .unwrap()
            .codex
            .as_mut()
            .unwrap()
            .eligible = Some(1);
        observe(&mut c, &ready, 5_510);
        assert!(c.next(Duration::from_secs(5_510)).is_none());
        observe(&mut c, &s, 7_400);
        assert_eq!(
            c.next(Duration::from_secs(7_400)).unwrap().kind,
            Kind::QuotaExhausted
        );
        c.finish();
        observe(&mut c, &s, 7_410);
        assert!(c.next(Duration::from_secs(7_410)).is_none());
    }

    #[test]
    fn account_limit_survives_context_loss_and_rearms_after_recovery() {
        let mut c = Controller::default();
        let mut s = quota_snapshot("failover");
        s.pools = None;
        let now = chrono::Utc::now();
        let q = s.accounts[0].quota_notice.as_mut().unwrap();
        q.observed_at = now - chrono::Duration::minutes(60);
        q.reset_at = None;
        observe(&mut c, &s, 0);
        assert!(c.next(Duration::ZERO).is_some());
        c.finish();
        let mut q = s.accounts[0].quota_notice.take().unwrap();
        observe(&mut c, &s, 1800);
        q.observed_at = now - chrono::Duration::minutes(10);
        q.reset_at = Some(now + chrono::Duration::days(2));
        q.window = Some("secondary".into());
        s.accounts[0].quota_notice = Some(q.clone());
        observe(&mut c, &s, 3600);
        assert!(c.next(Duration::from_secs(3600)).is_none());
        assert_eq!(
            c.account_shown.values().next().unwrap().reset,
            q.reset_at.map(|v| v.timestamp())
        );
        // A reading before the limit is not recovery. A newer usable reading is.
        s.accounts[0].quota_notice = None;
        s.accounts[0].windows = serde_json::from_value(json!([{
            "name":"7d", "used_pct":20.0, "observed_at": now - chrono::Duration::hours(2)
        }]))
        .unwrap();
        observe(&mut c, &s, 3610);
        assert_eq!(c.account_shown.len(), 1);
        s.accounts[0].windows[0].observed_at =
            Some((now - chrono::Duration::minutes(1)).to_rfc3339());
        observe(&mut c, &s, 3620);
        assert!(c.account_shown.is_empty());
        q.observed_at = now;
        s.accounts[0].quota_notice = Some(q);
        observe(&mut c, &s, 3630);
        assert!(c.next(Duration::from_secs(3630)).is_some());
    }

    #[test]
    fn account_limit_distinguishes_windows_actions_and_new_periods() {
        let mut c = Controller::default();
        let mut s = quota_snapshot("failover");
        s.pools = None;
        let first = s.accounts[0].quota_notice.clone().unwrap();
        for (t, window, shift, model, show) in [
            (0, "7d", 0, false, true),
            (1800, "7d", 119, false, false),
            (1801, "5h", 0, false, true),
            (1802, "7d", 0, false, false),
            (1803, "7d", 0, true, true),
            (1804, "7d", 604800, false, true),
        ] {
            let q = s.accounts[0].quota_notice.as_mut().unwrap();
            q.reset_at = first.reset_at.map(|v| v + chrono::Duration::seconds(shift));
            q.window = Some(window.into());
            q.model_limited = model;
            observe(&mut c, &s, t);
            assert_eq!(c.next(Duration::from_secs(t)).is_some(), show, "at {t}");
            c.finish();
        }
        s.accounts[0].quota_notice.as_mut().unwrap().action = qb_tray::QuotaAction::Credits;
        observe(&mut c, &s, 1805);
        assert_eq!(
            c.next(Duration::from_secs(1805)).unwrap().kind,
            Kind::QuotaCredits
        );
    }

    #[test]
    fn account_limit_context_gap_during_shell_call_does_not_replay() {
        let mut c = Controller::default();
        let mut s = quota_snapshot("failover");
        s.pools = None;
        observe(&mut c, &s, 0);
        let sending = c.dispatch(Duration::ZERO, || None).unwrap();
        let notice = s.accounts[0].quota_notice.take();
        observe(&mut c, &s, 1);
        s.accounts[0].quota_notice = notice;
        observe(&mut c, &s, 2);
        c.shown(&sending, Duration::from_secs(3));
        c.finish();
        assert!(c.next(Duration::from_secs(4)).is_none());
    }

    #[test]
    fn account_limit_commits_only_the_notice_accepted_by_windows() -> anyhow::Result<()> {
        let mut c = Controller::default();
        let mut s = quota_snapshot("failover");
        s.pools = None;
        observe(&mut c, &s, 0);
        let _refused = c.dispatch(Duration::ZERO, || None).unwrap();
        observe(&mut c, &s, 1);
        assert!(c.pending.is_empty());
        c.finish();
        assert!(c.exhausted_memory_to_save().is_none());
        observe(&mut c, &s, 2);
        let accepted = c.dispatch(Duration::from_secs(2), || None).unwrap();
        let old = s.clone();
        s.accounts[0].quota_notice.as_mut().unwrap().window = Some("5h".into());
        observe(&mut c, &s, 3);
        c.shown(&accepted, Duration::from_secs(4));
        c.finish();
        let home = tempfile::tempdir()?;
        let saved = c.exhausted_memory_to_save().unwrap();
        crate::tray_preferences::save_notice_memory(home.path(), saved.clone())?;
        assert_eq!(
            crate::tray_preferences::load_notice_memory(home.path()),
            saved
        );
        let bytes = std::fs::read_to_string(home.path().join("state/tray-notices.json"))?;
        assert!(!bytes.contains("acct-alpha") && !bytes.contains("hello.sample-acct"));
        let mut restarted = Controller::default();
        restarted.restore_exhausted(saved);
        observe(&mut restarted, &old, 0);
        assert!(restarted.next(Duration::ZERO).is_none());
        assert!(c.next(Duration::from_secs(5)).is_some());
        Ok(())
    }

    #[test]
    fn account_limit_is_not_a_half_hour_reminder() {
        for action in ["failover", "credits"] {
            for provider in ["claude", "codex"] {
                let mut s = quota_snapshot(action);
                for a in &mut s.accounts {
                    a.provider = provider.into();
                }
                s.pools = None;
                let mut c = Controller::default();
                observe(&mut c, &s, 0);
                let first = c.next(Duration::ZERO).unwrap();
                assert_eq!(first.target, Target::Account("a".into()));
                c.finish();
                for at in [1799, 1800, 3601, 7200] {
                    observe(&mut c, &s, at);
                    assert!(
                        c.next(Duration::from_secs(at)).is_none(),
                        "{provider}/{action} at {at}"
                    );
                }
                let saved = c.exhausted_memory();
                let mut restarted = Controller::default();
                restarted.restore_exhausted(saved);
                observe(&mut restarted, &s, 0);
                assert!(restarted.next(Duration::ZERO).is_none());
            }
        }
    }

    #[test]
    fn quota_actions_renotify_but_refresh_and_allow_off_do_not_and_exhaustion_is_not_duplicated() {
        let mut c = Controller::default();
        for (t, action, kind, text) in [
            (0, "credits", Kind::QuotaCredits, "유료 크레딧"),
            (
                1,
                "failover",
                Kind::QuotaFailover,
                "hello.sample-acct 계정으로 이어서 처리",
            ),
            (
                2,
                "exhausted",
                Kind::QuotaExhausted,
                "새 요청은 오류로 끝납니다",
            ),
        ] {
            let mut s = quota_snapshot(action);
            // Keep generic exhaustion out of the first two fixture cases.
            if action != "exhausted" {
                s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
            }
            observe(&mut c, &s, t);
            let n = c.next(Duration::from_secs(t)).unwrap();
            assert_eq!(n.kind, kind);
            if action == "exhausted" {
                assert_eq!(n.title, "Codex 계정 모두 한도 도달");
                assert_eq!(n.target, Target::Provider("codex".into()));
            } else {
                assert!(n.title.contains("acct-alpha"));
            }
            assert!(!n.title.contains('@'));
            assert!(n.text.contains(text));
            if action == "exhausted" {
                assert!(n.text.contains("가장 빠른 초기화: hello.sample-acct"));
            }
            c.finish();
            assert!(c.next(Duration::from_secs(t)).is_none());
            s.accounts[0].allow_credits = true;
            observe(&mut c, &s, t);
            s.accounts[0].allow_credits = false;
            observe(&mut c, &s, t);
            assert!(c.next(Duration::from_secs(t)).is_none());
        }
    }

    #[test]
    fn absent_context_rate_preferences_and_expiry_cannot_claim_paid_credits_or_limit() {
        for reason in ["quota", "rate"] {
            let mut s = snapshot(
                json!({"kind":"cooling","reason":reason,"scope":"account","until":"2099-01-01T00:00:00Z"}),
                "active",
                Some(1),
            );
            s.accounts[0].allow_credits = true;
            let mut c = Controller::default();
            observe(&mut c, &s, 0);
            assert!(c.next(Duration::ZERO).is_none());
            s.accounts[0].allow_credits = false;
            observe(&mut c, &s, 1);
            assert!(c.next(Duration::from_secs(1)).is_none());
            assert_eq!(c.presentation().badge, Badge::Normal);
        }
        let mut s = quota_snapshot("credits");
        s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
        s.accounts[0].quota_notice.as_mut().unwrap().reset_at =
            Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        assert!(c.next(Duration::ZERO).is_none());
        // No UI reset-hold heuristic: core alone decides whether to emit context.
        s.accounts[0].quota_notice.as_mut().unwrap().reset_at =
            Some(chrono::Utc::now() + chrono::Duration::seconds(5));
        observe(&mut c, &s, 1);
        assert_eq!(
            c.next(Duration::from_secs(1)).unwrap().kind,
            Kind::QuotaCredits
        );
        c.finish();
        let mut fresh = Controller::default();
        observe(&mut fresh, &s, 0);
        s.accounts[0].quota_notice = None;
        observe(&mut fresh, &s, 1);
        assert!(fresh.next(Duration::from_secs(1)).is_none());
    }

    #[test]
    fn account_specific_relogin_cpa_billing_and_organisation_copy() {
        let wall: SystemTime = "2026-10-18T12:00:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
            .into();
        let mut s = snapshot(
            json!({"kind":"cooling","reason":"payment","scope":"account","until":"2026-10-18T15:00:00Z"}),
            "active",
            Some(0),
        );
        s.accounts[0].email = Some("hello.sample-acct@example.test".into());
        s.accounts[0].provider = "claude".into();
        s.pools = serde_json::from_value(json!({"claude":{"eligible":0}})).unwrap();
        let (title, body) = account_message(&s, &s.accounts[0], Kind::Billing, wall);
        assert_eq!(title, "hello.sample-acct · Claude 결제 거절");
        assert_eq!(
            body,
            format!(
                "{}까지 이 계정을 쉽니다.",
                qb_tray::v2_notices::time("2026-10-18T15:00:00Z".parse().unwrap(), wall)
            )
        );
        let (_, body) = account_message(&s, &s.accounts[0], Kind::Relogin, wall);
        assert!(body.contains("처리할 다른 계정이 없습니다"));
        s.pools.as_mut().unwrap().claude.as_mut().unwrap().eligible = Some(1);
        // A pool can include self; the explicit core field decides alternatives.
        let (_, body) = account_message(&s, &s.accounts[0], Kind::Relogin, wall);
        assert!(body.contains("처리할 다른 계정이 없습니다"));
        s.accounts[0].has_alternative = true;
        let (_, body) = account_message(&s, &s.accounts[0], Kind::Relogin, wall);
        assert!(body.contains("그동안 다른 계정이 처리합니다"));
        let (_, body) = account_message(&s, &s.accounts[0], Kind::Billing, wall);
        assert!(body.ends_with("까지 이 계정을 쉬고 다른 계정이 처리합니다."));
        let (title, body) = account_message(&s, &s.accounts[0], Kind::LinkStale, wall);
        assert!(title.contains("CPA 갱신 멈춤"));
        assert!(body.contains("CPA가 이 계정의 토큰을 갱신하지 않습니다"));
        let (_, body) = account_message(&s, &s.accounts[0], Kind::OrganisationDenied, wall);
        assert_eq!(
            body,
            format!(
                "이 계정은 {}까지 쉽니다.",
                qb_tray::v2_notices::time("2026-10-18T15:00:00Z".parse().unwrap(), wall)
            )
        );
    }

    #[test]
    fn quota_pool_without_resolved_context_never_bypasses_reset_hold_suppression() {
        for remaining in [5, 172800] {
            let mut s = quota_snapshot("exhausted");
            let context = s.accounts[0].quota_notice.take().unwrap();
            s.accounts[0].health = json!({"kind":"cooling","reason":"quota","scope":"account",
                "until":chrono::Utc::now()+chrono::Duration::seconds(remaining)});
            s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(0);
            let mut c = Controller::default();
            observe(&mut c, &s, 0);
            assert!(
                c.next(Duration::ZERO).is_none(),
                "generic pool toast bypassed the core's hold decision"
            );
            assert_eq!(c.presentation().badge, Badge::Attention);
            // Once the relay really resolves exhaustion, the same pool can notify.
            s.accounts[0].quota_notice = Some(context);
            observe(&mut c, &s, 1);
            assert_eq!(
                c.next(Duration::from_secs(1)).unwrap().kind,
                Kind::QuotaExhausted
            );
        }
    }

    #[test]
    fn long_account_title_keeps_provider_window_inside_native_utf16_buffer() {
        for local in [
            "long-synthetic-account".repeat(8),
            "synthetic-😀".repeat(30),
        ] {
            let mut s = quota_snapshot("failover");
            s.accounts[0].email = Some(format!("{local}@example.test"));
            s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
            let mut c = Controller::default();
            observe(&mut c, &s, 0);
            let notice = c.next(Duration::ZERO).unwrap();
            let native = shell_text::<64>(&notice.title);
            let end = native.iter().position(|unit| *unit == 0).unwrap();
            assert_eq!(String::from_utf16(&native[..end]).unwrap(), notice.title);
            assert!(notice.title.ends_with("Codex 주간 한도 도달"));
            assert!(notice.title.contains('…'));
        }
    }

    #[test]
    fn authoritative_snapshot_updates_queued_target_and_reset_without_renotifying() {
        for action in ["failover", "exhausted"] {
            let mut s = quota_snapshot(action);
            if action == "failover" {
                s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
            }
            let mut successor = s.accounts[1].clone();
            successor.id = "c".into();
            successor.email = Some("fresh-successor@example.test".into());
            s.accounts.push(successor);
            let mut c = Controller::default();
            observe(&mut c, &s, 0); // Queued, never shown.
            assert_eq!(c.pending.len(), 1);
            let original = c.pending[0].text.clone();
            let context = s.accounts[0].quota_notice.as_mut().unwrap();
            context.next_account = Some("c".into());
            context.earliest_account = Some("c".into());
            context.reset_at = Some("2099-02-02T03:04:00Z".parse().unwrap());
            observe(&mut c, &s, 1);
            assert_eq!(c.pending.len(), 1);
            let notice = c.next(Duration::from_secs(1)).unwrap();
            assert!(notice.text.contains("fresh-successor"));
            assert!(!notice.text.contains("hello.sample-acct"));
            assert_ne!(notice.text, original);
            c.finish();
            // A change after delivery remains within the same-kind debounce.
            s.accounts[0].quota_notice.as_mut().unwrap().next_account = Some("b".into());
            s.accounts[0]
                .quota_notice
                .as_mut()
                .unwrap()
                .earliest_account = Some("b".into());
            observe(&mut c, &s, 2);
            assert!(c.next(Duration::from_secs(2)).is_none());
        }
    }

    #[test]
    fn older_context_is_suppressed_and_earliest_null_or_unknown_id_stays_truthful() {
        let mut s = quota_snapshot("exhausted");
        s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
        s.accounts[0].last_relevant_state_at = Some("2026-01-01T00:00:01Z".parse().unwrap());
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        assert!(c.next(Duration::ZERO).is_none());
        s.accounts[0].last_relevant_state_at = Some("2026-01-01T00:00:00Z".parse().unwrap());
        s.accounts[0]
            .quota_notice
            .as_mut()
            .unwrap()
            .earliest_account = Some("unknown-id".into());
        observe(&mut c, &s, 1);
        assert!(
            c.next(Duration::from_secs(1))
                .unwrap()
                .text
                .starts_with("가장 빠른 초기화:")
        );
        s.accounts[0]
            .quota_notice
            .as_mut()
            .unwrap()
            .earliest_account = None;
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        let text = c.next(Duration::ZERO).unwrap().text;
        assert!(text.contains("가장 빠른 초기화:"));
        assert!(!text.contains("acct-alpha"));
        assert!(!text.contains("hello.sample-acct"));
    }
    fn snapshot(health: serde_json::Value, state: &str, eligible: Option<u64>) -> TraySnapshot {
        serde_json::from_value(json!({"accounts":[{"id":"cx-synthetic","provider":"codex",
            "user_state":state,"source":{"kind":"cpa","mode":"adopted"},"health":health}],
            "pools":eligible.map(|n| json!({"codex":{"eligible":n}})).unwrap_or_default()}))
        .unwrap()
    }
    fn observe(c: &mut Controller, s: &TraySnapshot, t: u64) {
        c.snapshot(
            s,
            true,
            false,
            s.accounts.len(),
            SystemTime::now(),
            Duration::from_secs(t),
        );
    }
    #[test]
    fn relogin_once_until_recovered_even_after_restart() {
        let stale = snapshot(json!({"kind":"needs_relogin"}), "active", Some(1));
        let ready = snapshot(json!({"kind":"ready"}), "active", Some(1));
        let mut c = Controller::default();
        observe(&mut c, &stale, 0);
        assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::Relogin);
        c.finish();
        for t in [1, 1799, 1800, 3600, 86400] {
            observe(&mut c, &stale, t);
            assert!(c.next(Duration::from_secs(t)).is_none(), "duplicate at {t}");
        }
        let home = tempfile::tempdir().unwrap();
        crate::tray_preferences::save_relogin(home.path(), &c.relogin_to_save().unwrap()).unwrap();
        let mut c = Controller::default();
        c.restore_relogin(crate::tray_preferences::load_relogin(home.path()));
        observe(&mut c, &stale, 0);
        assert!(c.next(Duration::ZERO).is_none());
        observe(&mut c, &ready, 1);
        observe(&mut c, &stale, 2);
        assert_eq!(c.next(Duration::from_secs(2)).unwrap().kind, Kind::Relogin);
        c.finish();
        observe(&mut c, &ready, 3);
        observe(&mut c, &stale, 4);
        assert_eq!(c.next(Duration::from_secs(4)).unwrap().kind, Kind::Relogin);
    }

    #[test]
    fn relogin_retry_delivery_and_recovery_during_shell_call() {
        let stale = snapshot(json!({"kind":"needs_relogin"}), "active", Some(1));
        let ready = snapshot(json!({"kind":"ready"}), "active", Some(1));
        let mut c = Controller::default();
        observe(&mut c, &stale, 0);
        let first = c.dispatch(Duration::ZERO, || None).unwrap();
        assert_eq!(first.kind, Kind::Relogin);
        observe(&mut c, &stale, 1);
        assert!(c.pending.is_empty());
        c.finish(); // 셸이 거절했다.
        assert!(c.relogin_to_save().is_none());
        observe(&mut c, &stale, 2);
        let second = c.dispatch(Duration::from_secs(2), || None).unwrap();
        observe(&mut c, &ready, 3);
        observe(&mut c, &stale, 4);
        c.shown(&second, Duration::from_secs(5));
        c.finish();
        assert!(c.relogin_to_save().is_none());
        assert_eq!(c.next(Duration::from_secs(6)).unwrap().kind, Kind::Relogin);
        assert!(c.relogin_to_save().is_some());
    }

    #[test]
    fn relogin_memory_ignores_gaps_and_distinguishes_accounts_and_renewed_login() {
        let mut stale = snapshot(json!({"kind":"needs_relogin"}), "active", Some(1));
        stale.accounts[0].last_refresh_at = Some("2026-12-01T00:00:00Z".into());
        let mut c = Controller::default();
        observe(&mut c, &stale, 0);
        assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::Relogin);
        c.finish();
        let saved = c.relogin_to_save().unwrap();
        assert_eq!(saved.len(), 1);
        assert!(
            !serde_json::to_string(&saved)
                .unwrap()
                .contains("cx-synthetic")
        );
        assert_eq!(c.relogin_to_save().as_ref(), Some(&saved));
        c.relogin_saved(saved);
        assert!(c.relogin_to_save().is_none());
        let mut gap = stale.clone();
        gap.accounts.clear();
        observe(&mut c, &gap, 2);
        c.unavailable(0);
        stale.accounts[0].health["since"] = json!("2026-12-20T00:00:00Z");
        observe(&mut c, &stale, 3600);
        assert!(c.next(Duration::from_secs(3600)).is_none());
        assert_ne!(c.presentation().badge, Badge::Normal);
        let mut other = stale.accounts[0].clone();
        other.id = "cx-second".into();
        stale.accounts.push(other);
        observe(&mut c, &stale, 3601);
        assert_eq!(
            c.next(Duration::from_secs(3601)).unwrap().target,
            Target::Account("cx-second".into())
        );
        c.finish();
        let mut restarted = Controller::default();
        restarted.restore_relogin(c.relogin_to_save().unwrap());
        stale.accounts[0].last_refresh_at = Some("2026-12-21T00:00:00Z".into());
        observe(&mut restarted, &stale, 0);
        assert_eq!(
            restarted.next(Duration::ZERO).unwrap().target,
            Target::Account("cx-synthetic".into())
        );
        restarted.finish();
        observe(&mut restarted, &stale, 1);
        assert!(restarted.next(Duration::from_secs(1)).is_none());
    }

    #[test]
    fn relogin_first_seen_while_muted_is_announced_only_on_first_resume() {
        let mut s = snapshot(json!({"kind":"needs_relogin"}), "paused", Some(1));
        let mut c = Controller::default();
        for (t, state, show) in [
            (0, "paused", false),
            (1, "active", true),
            (2, "disabled", false),
            (3, "active", false),
        ] {
            s.accounts[0].user_state = state.into();
            observe(&mut c, &s, t);
            assert_eq!(c.next(Duration::from_secs(t)).is_some(), show);
            c.finish();
        }
    }

    #[test]
    fn hidden_tray_recovers_recent_burst_from_snapshot_once_without_badge_change() {
        let mut c = Controller::default();
        let mut s = snapshot(json!({"kind":"ready"}), "active", Some(1));
        s.warnings = vec![crate::client::StateWarning::Burst {
            burst_new_sessions: 31,
            observed_at: chrono::Utc::now() - chrono::Duration::seconds(1),
        }];
        observe(&mut c, &s, 0);
        assert_eq!(c.presentation().badge, Badge::Normal);
        assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::Burst);
        c.finish();
        observe(&mut c, &s, 10);
        assert!(c.next(Duration::from_secs(10)).is_none());
        match &mut s.warnings[0] {
            crate::client::StateWarning::Burst { observed_at, .. }
            | crate::client::StateWarning::MoveReread { observed_at, .. }
            | crate::client::StateWarning::MoveBreaker { observed_at, .. } => {
                *observed_at = chrono::Utc::now() - chrono::Duration::minutes(11);
            }
        }
        let mut fresh = Controller::default();
        observe(&mut fresh, &s, 0);
        assert!(fresh.next(Duration::ZERO).is_none());
    }

    #[test]
    fn r14_runtime_warnings_decode_name_moves_and_expire_without_repeat() {
        for (kind, expected) in [
            ("move_breaker", Kind::MoveBreaker),
            ("move_reread", Kind::MoveReread),
        ] {
            let mut s = snapshot(json!({"kind":"ready"}), "active", Some(1));
            s.accounts[0].label = Some("테스트 계정".into());
            s.warnings = vec![if kind == "move_breaker" {
                crate::client::StateWarning::MoveBreaker {
                    observed_at: chrono::Utc::now() - chrono::Duration::seconds(1),
                    move_list: vec![qb_proto::admin_warning::AdminMovePair {
                        from: "cx-synthetic".into(),
                        to: "cx-other".into(),
                    }],
                    until: chrono::Utc::now() + chrono::Duration::minutes(4),
                    session: "0123456789ab".into(),
                    from: "cx-synthetic".into(),
                    to: "cx-other".into(),
                    reason: "global_trip".into(),
                    forced: false,
                }
            } else {
                crate::client::StateWarning::MoveReread {
                    observed_at: chrono::Utc::now() - chrono::Duration::seconds(1),
                    reread_tokens: 1234,
                    known_count: 2,
                    unknown_count: 1,
                }
            }];
            let mut controller = Controller::default();
            observe(&mut controller, &s, 0);
            let notice = controller.next(Duration::ZERO).unwrap();
            assert_eq!(notice.kind, expected);
            assert!(notice.text.contains(if kind == "move_breaker" {
                "테스트 계정 → cx-other"
            } else {
                "최소 1234 토큰"
            }));
            controller.finish();
            observe(&mut controller, &s, 1);
            assert!(controller.next(Duration::from_secs(1)).is_none());
            match &mut s.warnings[0] {
                crate::client::StateWarning::Burst { observed_at, .. }
                | crate::client::StateWarning::MoveReread { observed_at, .. }
                | crate::client::StateWarning::MoveBreaker { observed_at, .. } => {
                    *observed_at = chrono::Utc::now() - chrono::Duration::minutes(11);
                }
            }
            let mut fresh = Controller::default();
            observe(&mut fresh, &s, 0);
            assert!(fresh.next(Duration::ZERO).is_none());
        }
    }

    #[test]
    fn r271_plan_exclusions_mute_all_surfaces_and_restore_assignable_relogin_once() {
        for (plan, health) in [
            ("free", "ready"),
            ("free", "needs_relogin"),
            ("pro", "plan_without_claude_code"),
        ] {
            let active: TraySnapshot = serde_json::from_value(json!({"accounts":[{
                "id":"cl-synthetic","provider":"claude","plan":"pro","user_state":"active",
                "source":{"kind":"cpa","mode":"adopted"},"health":{"kind":"needs_relogin"}}],
                "pools":{"claude":{"eligible":1}}}))
            .unwrap();
            let mut muted = active.clone();
            muted.accounts[0].plan = Some(plan.into());
            muted.accounts[0].health = json!({"kind":health});
            muted
                .pools
                .as_mut()
                .unwrap()
                .claude
                .as_mut()
                .unwrap()
                .eligible = Some(0);
            let mut c = Controller::default();
            observe(&mut c, &active, 0);
            assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::Relogin);
            observe(&mut c, &muted, 1);
            assert!(c.active.is_none() && c.pending.is_empty());
            assert_eq!(c.finish(), None);
            assert_eq!(c.presentation().badge, Badge::Normal);
            assert!(c.next(Duration::from_secs(1)).is_none(), "{plan}/{health}");
            let view = projection(&muted, SystemTime::now()).unwrap();
            assert_eq!(view.summaries.iter().map(|s| s.todo).sum::<usize>(), 0);
            let row = qb_tray::v2_notices::account_row(&view, "claude", "cl-synthetic").unwrap();
            assert!(row.action.is_none());
            assert_eq!(row.chip.as_ref().unwrap().tone, qb_tray::v2::Tone::Off);
            assert!(
                qb_tray::v2_notices::account_message(
                    &view,
                    "claude",
                    "cl-synthetic",
                    qb_tray::v2_notices::AccountKind::Relogin,
                    false,
                    SystemTime::now()
                )
                .is_none()
            );
            for kind in [
                Kind::Relogin,
                Kind::LinkStale,
                Kind::Limit,
                Kind::QuotaCredits,
                Kind::QuotaFailover,
                Kind::QuotaExhausted,
                Kind::Billing,
                Kind::StoreError,
                Kind::OrganisationDenied,
            ] {
                c.enqueue(
                    Signal {
                        subject: Subject::Account {
                            provider: "claude",
                            id: "cl-synthetic",
                        },
                        kind,
                    },
                    Duration::from_secs(2),
                );
                assert!(c.next(Duration::from_secs(2)).is_some());
                observe(&mut c, &muted, 2);
                assert!(
                    c.pending.is_empty() && c.active.is_none(),
                    "{kind:?}/{plan}/{health}"
                );
                assert_eq!(c.finish(), None);
            }
            observe(&mut c, &active, 3);
            // 알림 제외만으로는 이전 로그인 문제가 해결되지 않는다.
            assert_eq!(
                c.next(Duration::from_secs(3)).map(|n| n.kind),
                (health == "ready").then_some(Kind::Relogin)
            );
            c.finish();
            observe(&mut c, &active, 4);
            assert!(c.next(Duration::from_secs(4)).is_none());
        }
        // A quiet Free account's retained quota hold must not hide the legitimate
        // provider alert for a different, assignable account needing re-login.
        let mixed: TraySnapshot = serde_json::from_value(json!({"accounts":[
            {"id":"cl-free","provider":"claude","plan":"free","user_state":"active",
             "source":"oauth","health":{"kind":"cooling","reason":"quota","scope":"account","until":"2099-01-01T00:00:00Z"}},
            {"id":"cl-paid","provider":"claude","plan":"pro","user_state":"active",
             "source":"oauth","health":{"kind":"needs_relogin"}}],
             "pools":{"claude":{"eligible":0}}})).unwrap();
        let mut controller = Controller::default();
        observe(&mut controller, &mixed, 0);
        assert!(
            controller
                .pending
                .iter()
                .any(|n| n.kind == Kind::ProviderExhausted)
        );
        assert!(
            controller
                .pending
                .iter()
                .any(|n| n.target == Target::Account("cl-paid".into()) && n.kind == Kind::Relogin)
        );
        assert!(
            !controller
                .pending
                .iter()
                .any(|n| n.target == Target::Account("cl-free".into()))
        );
    }

    #[test]
    fn owned_disabled_relogin_is_quiet_and_missing_pools_do_not_invent_exhaustion() {
        let mut c = Controller::default();
        observe(
            &mut c,
            &snapshot(json!({"kind":"needs_relogin"}), "disabled", None),
            0,
        );
        assert_eq!(c.presentation().badge, Badge::Normal);
        assert!(c.next(Duration::ZERO).is_none());
    }
    #[test]
    fn r27_health_and_quota_notices_mute_and_reenable_once_without_old_throttle() {
        let mut cases = Vec::new();
        for (health, expected) in [
            (json!({"kind":"needs_relogin"}), Kind::Relogin),
            (
                json!({"kind":"cooling","reason":"link_stale","scope":"account","until":"2099-01-01T00:00:00Z"}),
                Kind::LinkStale,
            ),
            (
                json!({"kind":"cooling","reason":"permission","scope":"account","until":"2099-01-01T00:00:00Z"}),
                Kind::OrganisationDenied,
            ),
            (
                json!({"kind":"cooling","reason":"payment","scope":"account","until":"2099-01-01T00:00:00Z"}),
                Kind::Billing,
            ),
            (
                json!({"kind":"cooling","reason":"store_error","scope":"account","until":"2099-01-01T00:00:00Z"}),
                Kind::StoreError,
            ),
        ] {
            cases.push((snapshot(health, "active", None), expected));
        }
        for (action, expected) in [
            ("credits", Kind::QuotaCredits),
            ("failover", Kind::QuotaFailover),
            ("exhausted", Kind::QuotaExhausted),
        ] {
            let mut s = quota_snapshot(action);
            s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
            cases.push((s, expected));
        }
        for (active, expected) in cases {
            for state in ["paused", "disabled"] {
                let mut muted = active.clone();
                muted.accounts[0].user_state = state.into();
                let mut c = Controller::default();
                observe(&mut c, &active, 0);
                assert_eq!(c.next(Duration::ZERO).unwrap().kind, expected);
                c.finish();
                observe(&mut c, &muted, 1);
                assert!(c.pending.is_empty(), "{expected:?}/{state}");
                assert!(c.next(Duration::from_secs(1)).is_none());
                observe(&mut c, &active, 2);
                let again = c.next(Duration::from_secs(2)).map(|n| n.kind);
                assert_eq!(again, (expected != Kind::Relogin).then_some(expected));
                c.finish();
                observe(&mut c, &active, 3);
                assert!(c.next(Duration::from_secs(3)).is_none());
                let mut queued = Controller::default();
                observe(&mut queued, &active, 0);
                observe(&mut queued, &muted, 1);
                assert!(queued.next(Duration::from_secs(1)).is_none());
            }
        }
    }

    #[test]
    fn r27_muting_does_not_replay_recovered_health_or_silence_global_provider_alerts() {
        for state in ["paused", "disabled"] {
            let mut c = Controller::default();
            let mut s = snapshot(json!({"kind":"needs_relogin"}), "active", Some(1));
            observe(&mut c, &s, 0);
            assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::Relogin);
            s.accounts[0].user_state = state.into();
            observe(&mut c, &s, 1);
            assert!(c.active.is_none() && c.pending.is_empty());
            assert_eq!(c.finish(), None);
            assert_eq!(c.presentation().badge, Badge::Normal);
            s.accounts[0].user_state = "active".into();
            s.accounts[0].health = json!({"kind":"ready"});
            observe(&mut c, &s, 2);
            assert!(c.next(Duration::from_secs(2)).is_none());
            s.accounts[0].user_state = state.into();
            s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(0);
            observe(&mut c, &s, 3);
            assert!(
                c.next(Duration::from_secs(3)).is_none(),
                "off-only pool is not exhausted"
            );
            let other = snapshot(json!({"kind":"ready"}), "active", None)
                .accounts
                .remove(0);
            let mut other = other;
            other.id = "another-active-account".into();
            s.accounts.push(other);
            c.restarted(Duration::from_secs(4));
            observe(&mut c, &s, 4);
            assert_eq!(
                c.next(Duration::from_secs(4)).unwrap().kind,
                Kind::CoreRestart
            );
            c.finish();
            assert_eq!(
                c.next(Duration::from_secs(4)).unwrap().kind,
                Kind::ProviderExhausted
            );
        }
    }

    #[test]
    fn pending_recovery_is_pruned_and_stale_or_model_cooling_is_not_a_notice() {
        let mut c = Controller::default();
        observe(
            &mut c,
            &snapshot(json!({"kind":"needs_relogin"}), "active", None),
            0,
        );
        observe(
            &mut c,
            &snapshot(json!({"kind":"ready"}), "active", Some(1)),
            1,
        );
        assert!(c.next(Duration::from_secs(1)).is_none());
        for health in [
            json!({"kind":"cooling","reason":"quota","scope":"account","until":"2000-01-01T00:00:00Z"}),
            json!({"kind":"cooling","reason":"permission","scope":"model:x","until":"2099-01-01T00:00:00Z"}),
        ] {
            observe(&mut c, &snapshot(health, "active", None), 2);
            assert!(c.next(Duration::from_secs(2)).is_none());
        }
    }
    #[test]
    fn core_failure_defers_notices_and_thirty_minute_debounce_survives_refresh() {
        let s = snapshot(json!({"kind":"ready"}), "active", Some(0));
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        c.unavailable(1);
        assert!(c.next(Duration::ZERO).is_none());
        observe(&mut c, &s, 1);
        assert_eq!(
            c.next(Duration::from_secs(1)).unwrap().kind,
            Kind::ProviderExhausted
        );
        c.finish();
        observe(&mut c, &s, 1799);
        assert!(c.next(Duration::from_secs(1799)).is_none());
        observe(&mut c, &s, 1800);
        assert!(c.next(Duration::from_secs(1800)).is_some());
    }
    #[test]
    fn d38_automation_and_account_balloons_keep_their_own_click_targets() {
        let mut c = Controller::default();
        let s = snapshot(json!({"kind":"needs_relogin"}), "active", Some(1));
        observe(&mut c, &s, 0);
        let account = Target::Account("cx-synthetic".into());
        assert_eq!(c.next(Duration::ZERO).unwrap().target, account);
        assert!(
            c.dispatch(Duration::from_secs(1), || panic!(
                "reminder taken while busy"
            ))
            .is_none()
        );
        assert_eq!(c.finish(), Some(account));
        c.restarted(Duration::from_secs(2));
        let warning = c
            .dispatch(Duration::from_secs(2), || {
                Some(AutomationNotice {
                    title: "Automation",
                    text: "Scheduled".into(),
                    forced: false,
                })
            })
            .unwrap();
        assert_eq!(warning.target, Target::ResetAutomation);
        observe(&mut c, &s, 3);
        assert!(c.next(Duration::from_secs(3)).is_none());
        assert_eq!(c.finish(), Some(Target::ResetAutomation));
        assert_eq!(
            c.next(Duration::from_secs(3)).unwrap().kind,
            Kind::CoreRestart
        );
        assert_eq!(c.finish(), Some(Target::Core));
    }

    #[test]
    fn d38_muted_balloon_waits_for_shell_and_missing_callbacks_expire() {
        let mut c = Controller::default();
        let mut s = snapshot(json!({"kind":"needs_relogin"}), "active", Some(1));
        observe(&mut c, &s, 0);
        assert_eq!(c.next(Duration::ZERO).unwrap().kind, Kind::Relogin);
        s.accounts[0].user_state = "paused".into();
        observe(&mut c, &s, 1);
        assert!(
            c.dispatch(Duration::from_secs(1), || panic!(
                "shell still owns the icon"
            ))
            .is_none()
        );
        assert_eq!(c.finish(), None);
        c.unavailable(1);
        let stop = c
            .dispatch(Duration::from_secs(2), || {
                Some(AutomationNotice {
                    title: "Automation",
                    text: "Stopped".into(),
                    forced: true,
                })
            })
            .unwrap();
        assert_eq!(stop.kind, Kind::StoreError);
        c.restarted(Duration::from_secs(3));
        observe(&mut c, &s, 3);
        assert!(c.next(Duration::from_secs(31)).is_none());
        assert_eq!(
            c.next(Duration::from_secs(32)).unwrap().kind,
            Kind::CoreRestart
        );
        assert_eq!(c.finish(), Some(Target::Core));
    }

    #[test]
    fn balloons_are_serialized_and_burst_data_never_becomes_user_text() {
        let mut c = Controller::default();
        observe(
            &mut c,
            &snapshot(json!({"kind":"ready"}), "active", Some(1)),
            0,
        );
        c.burst(31, Duration::ZERO);
        c.burst(999, Duration::ZERO);
        let burst = c.next(Duration::ZERO).unwrap();
        assert_eq!(burst.kind, Kind::Burst);
        assert!(!burst.text.contains("999"));
        assert!(c.next(Duration::ZERO).is_none());
        assert_eq!(c.finish(), Some(Target::Core));
        assert!(c.next(Duration::ZERO).is_none());
    }
    #[test]
    fn expired_burst_is_not_replayed_and_restart_has_its_own_debounce() {
        let mut c = Controller::default();
        observe(
            &mut c,
            &snapshot(json!({"kind":"ready"}), "active", Some(1)),
            0,
        );
        c.burst(31, Duration::ZERO);
        assert!(c.next(Duration::from_secs(600)).is_none());
        c.restarted(Duration::from_secs(600));
        let notice = c.next(Duration::from_secs(600)).unwrap();
        assert_eq!(notice.kind, Kind::CoreRestart);
        assert_eq!(c.finish(), Some(Target::Core));
        c.restarted(Duration::from_secs(601));
        assert!(c.next(Duration::from_secs(601)).is_none());
    }
    #[test]
    fn v2_shell_matches_projected_summary_and_ignores_legacy_attention() {
        for health in [
            json!({"kind":"ready"}),
            json!({"kind":"cooling","reason":"quota","scope":"account","until":"2099-01-01T00:00:00Z"}),
        ] {
            let s = snapshot(health, "active", Some(1));
            let now = SystemTime::now();
            let v = projection(&s, now).unwrap();
            let mut c = Controller::default();
            c.snapshot(&s, true, true, s.accounts.len(), now, Duration::ZERO);
            assert_eq!(c.presentation().badge, Badge::Normal);
            assert_eq!(c.presentation().tooltip, v.tray_tooltip);
            assert!(c.presentation().tooltip.contains("Codex 사용 가능"));
            c.unavailable(s.accounts.len());
            assert_eq!(c.presentation().badge, Badge::Error);
            assert_eq!(
                c.presentation().tooltip,
                "quota-baton · 코어에 연결할 수 없음"
            );
        }
    }

    #[test]
    fn allow_off_prunes_unsent_paid_notice_and_preferences_alone_never_notify() {
        let mut s = quota_snapshot("credits");
        s.pools.as_mut().unwrap().codex.as_mut().unwrap().eligible = Some(1);
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        assert_eq!(c.pending.len(), 1);
        s.accounts[0].allow_credits = false;
        observe(&mut c, &s, 1);
        assert!(c.pending.is_empty());
        assert!(c.next(Duration::from_secs(1)).is_none());
        let mut fresh = Controller::default();
        observe(&mut fresh, &s, 0);
        assert!(fresh.next(Duration::ZERO).is_none());
        s.accounts[0].quota_notice = None;
        s.accounts[0].allow_credits = true;
        observe(&mut fresh, &s, 2);
        assert!(fresh.next(Duration::from_secs(2)).is_none());
    }

    #[test]
    fn store_error_uses_critical_kind_and_spec_copy() {
        let s = snapshot(
            json!({"kind":"cooling","reason":"store_error","scope":"account","until":"2099-01-01T00:00:00Z"}),
            "active",
            Some(0),
        );
        let mut c = Controller::default();
        observe(&mut c, &s, 0);
        let notice = c.next(Duration::ZERO).unwrap();
        assert_eq!(notice.kind, Kind::StoreError);
        assert!(notice.title.ends_with("토큰 저장 실패"));
        assert_eq!(
            notice.text,
            "토큰을 저장하지 못해 다시 시도하고 있습니다. 로그를 확인하세요."
        );
        assert_eq!(notice.target, Target::Account("cx-synthetic".into()));
        assert_eq!(c.presentation().badge, Badge::Attention);
    }

    #[test]
    fn shell_tooltip_is_terminated_and_never_splits_a_surrogate_pair() {
        let short: [u16; 3] = shell_text("가😀나");
        assert_eq!(String::from_utf16(&short[..1]).unwrap(), "가");
        assert_eq!(&short[1..], &[0, 0]);
        let exact: [u16; 4] = shell_text("가😀나");
        assert_eq!(String::from_utf16(&exact[..3]).unwrap(), "가😀");
        assert_eq!(exact[3], 0);
        let empty: [u16; 0] = shell_text("😀");
        assert!(empty.is_empty());
    }
}
