//! Message projection of actual selector gates; never selection authority.
use super::*;

impl AccountRuntime {
    /// Policy/move-guard shells already own the refusal and response envelope.
    /// Listing metadata here must not re-run selection or validate other state.
    pub(crate) async fn unavailable_message(
        &self,
        provider: Provider,
        model: Option<&str>,
        rejections: &BTreeMap<String, &'static str>,
    ) -> String {
        let store = self.store.clone();
        let accounts = crate::boxes::spawn_blocking(move || store.list())
            .await
            .ok()
            .and_then(Result::ok);
        format_accounts(
            provider,
            model,
            accounts.as_deref(),
            rejections,
            &BTreeMap::new(),
        )
    }

    pub(crate) async fn claude_refusal(
        &self,
        model: Option<&str>,
        rejections: &BTreeMap<String, &'static str>,
        detail: Option<(&Account, &'static str, Option<&ReserveBlock>, DateTime<Utc>)>,
    ) -> ClaudeRefusal {
        let store = self.store.clone();
        let mut accounts = crate::boxes::spawn_blocking(move || store.list())
            .await
            .ok()
            .and_then(Result::ok);
        let mut rejections = rejections.clone();
        let mut until = BTreeMap::new();
        let mut reserves = BTreeMap::new();
        if let Some((account, gate, reserve, deadline)) = detail {
            let accounts = accounts.get_or_insert_with(Vec::new);
            if !accounts.iter().any(|row| row.id == account.id) {
                accounts.push(account.clone());
            }
            rejections.insert(account.id.clone(), gate);
            until.insert(account.id.clone(), deadline);
            if let Some(reserve) = reserve {
                reserves.insert(account.id.clone(), (deadline, reserve.clone()));
            }
        }
        ClaudeRefusal::new(model, accounts.as_deref(), &rejections, &until, &reserves)
    }
}

use crate::accounts::health::{ReserveBlock, ReserveCause};

pub(crate) struct ClaudeRefusal {
    pub(crate) message: String,
    details: String,
}

/// Facts behind one local data-plane refusal, logged once (C6.5, D44).
/// Never holds labels, prompts, session or resume IDs or provider text.
#[derive(Clone)]
pub(crate) struct RefusalLog {
    provider: Provider,
    answer: &'static str,
    account: Option<String>,
    cause: Option<&'static str>,
    window: Option<&'static str>,
    reserve: Option<u8>,
    remaining: Option<f64>,
    retry_at: Option<DateTime<Utc>>,
    promo: bool,
    reasons: String,
}

impl RefusalLog {
    /// A Codex refusal. `quota` marks a genuine usage limit as the cause when
    /// no reserve block applies.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn codex(
        answer: &'static str,
        account: Option<&str>,
        block: Option<&ReserveBlock>,
        quota: bool,
        retry_at: Option<DateTime<Utc>>,
        promo: bool,
        reasons: String,
    ) -> Self {
        Self {
            provider: Provider::Codex,
            answer,
            account: account.map(|id| safe_id(id).to_owned()),
            cause: block.map(|b| b.cause.as_str()).or(quota.then_some("quota")),
            window: block.map(ReserveBlock::window),
            reserve: block.map(|b| b.reserve),
            remaining: block.and_then(|b| b.remaining),
            retry_at,
            promo,
            reasons,
        }
    }

    /// Names a non-reserve cause (`quota`, `auth`) when the caller knows it;
    /// a reserve block's own cause always wins.
    pub(crate) fn with_cause(mut self, cause: Option<&'static str>) -> Self {
        if self.window.is_none() {
            self.cause = cause.or(self.cause);
        }
        self
    }

    pub(crate) fn attach(self, response: &mut Response) {
        response.extensions_mut().insert(self);
    }

    fn take(response: &mut Response, provider: Provider) -> Option<Self> {
        if response
            .extensions()
            .get::<Self>()
            .is_some_and(|log| log.provider == provider)
        {
            response.extensions_mut().remove::<Self>()
        } else {
            None
        }
    }

    /// The single Codex log point (`RelayState::unavailable`).
    pub(crate) fn log_codex(response: &mut Response, websocket: bool) {
        let Some(log) = Self::take(response, Provider::Codex) else {
            return;
        };
        let dash = |value: Option<String>| value.unwrap_or_else(|| "-".into());
        tracing::warn!(
            provider = "codex",
            transport = if websocket { "ws_upgrade" } else { "http" },
            status = response.status().as_u16(),
            answer = log.answer,
            account = %dash(log.account),
            cause = log.cause.unwrap_or("-"),
            window = log.window.unwrap_or("-"),
            reserve = %dash(log.reserve.map(|r| r.to_string())),
            remaining = %dash(log.remaining.map(|r| format!("{r:.0}"))),
            retry_at = %dash(log.retry_at.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))),
            promo = log.promo,
            reasons = %log.reasons,
            "Quota Baton refused request"
        );
    }
}

/// Test helper (D44): the value parses exactly as Codex parses it
/// (`HeaderValue::to_str`), is bounded and has no trailing punctuation.
/// Returns the line Codex would render.
#[cfg(test)]
pub(crate) fn codex_render(headers: &axum::http::HeaderMap) -> String {
    let value = headers
        .get("x-codex-promo-message")
        .expect("x-codex-promo-message present");
    let promo = value
        .to_str()
        .expect("Codex parses the promo as visible ASCII");
    assert!(!promo.trim().is_empty());
    assert!(promo.len() <= 400, "{} bytes", promo.len());
    assert!(!promo.ends_with(['.', ',']), "{promo}");
    assert!(promo.starts_with("quota-baton: "), "{promo}");
    format!("You\u{2019}ve hit your usage limit. {promo}, or try again at \u{2026}")
}

/// What a Codex in-client explanation says caused the refusal (C6.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromoKind {
    Reserve,
    MoveGuard,
    Strict,
    Limit,
}

/// Codex renders `x-codex-promo-message` verbatim as
/// "You've hit your usage limit. {promo}, or try again at {time}." but drops
/// any value that is not visible ASCII (Codex 0.179.0). English only, at most
/// 400 bytes, no trailing punctuation (D44).
pub(crate) fn codex_promo(
    kind: PromoKind,
    account: &str,
    block: Option<&ReserveBlock>,
) -> Option<String> {
    let id = safe_id(account);
    let promo = if kind == PromoKind::Limit {
        format!(
            "quota-baton: account {id} reached its usage limit and no other Codex account can take this conversation"
        )
    } else {
        let block = block?;
        let window = if block.weekly { "weekly" } else { "5-hour" };
        let reserve = block.reserve;
        let action = format!(
            "To use it now, lower its {window} Keep unused amount under Accounts in the quota-baton app"
        );
        let evidence = match (block.cause, block.remaining) {
            (ReserveCause::Crossed, Some(_)) => None,
            (ReserveCause::Full, _) => None,
            (ReserveCause::Stale, _) => Some("its usage reading is out of date"),
            (ReserveCause::Expired, _) => Some("it has no usage reading since its reset"),
            (ReserveCause::Missing | ReserveCause::Crossed, _) => {
                Some("it has no usage reading yet")
            }
        };
        let clause = match (block.cause, evidence, block.remaining) {
            (ReserveCause::Full, _, _) => {
                format!("keeps its whole {window} quota ({reserve}%) in reserve")
            }
            (_, Some(evidence), _) => format!(
                "keeps a {reserve}% {window} reserve and {evidence}, so quota-baton is checking its usage again"
            ),
            (_, None, remaining) => format!(
                "has {:.0}% of its {window} quota left, at or below the {reserve}% you reserved",
                remaining.unwrap_or_default()
            ),
        };
        let joiner = if evidence.is_some() { ";" } else { ", and" };
        match kind {
            PromoKind::Reserve => format!(
                "quota-baton: account {id} {clause}{joiner} no other Codex account can take this conversation. {action}"
            ),
            PromoKind::MoveGuard => format!(
                "quota-baton: account {id} {clause}; another account is available, but move protection keeps this conversation here for now. {action}"
            ),
            PromoKind::Strict => format!(
                "quota-baton: this conversation is locked to account {id} (strict routing), which {clause}. {action} or change this conversation's routing"
            ),
            PromoKind::Limit => unreachable!(),
        }
    };
    (promo.len() <= 400
        && promo.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && !promo.ends_with(['.', ',']))
    .then_some(promo)
}

impl ClaudeRefusal {
    pub(super) fn new(
        model: Option<&str>,
        accounts: Option<&[Account]>,
        rejections: &BTreeMap<String, &'static str>,
        until: &BTreeMap<String, DateTime<Utc>>,
        reserves: &BTreeMap<String, (DateTime<Utc>, ReserveBlock)>,
    ) -> Self {
        let korean = crate::launch_diagnostics::korean();
        let rows = accounts.map(|accounts| {
            accounts
                .iter()
                .filter(|a| a.provider == Provider::Claude)
                .collect::<Vec<_>>()
        });
        let details = claude_details(korean, rows.as_deref(), rejections, until, reserves);
        let model = model.filter(|model| crate::catalog::valid_model_id(model));
        let head = match (korean, model) {
            (true, Some(model)) => {
                format!("quota-baton: {model} 요청에 사용할 수 있는 Claude 계정이 없습니다")
            }
            (true, None) => "quota-baton: 사용할 수 있는 Claude 계정이 없습니다".into(),
            (false, Some(model)) => {
                format!("quota-baton: no usable claude account for {model} now")
            }
            (false, None) => "quota-baton: no usable claude account".into(),
        };
        let message = format!("{head} — {details}");
        Self { message, details }
    }

    pub(crate) fn attach(self, response: &mut Response) {
        response.extensions_mut().insert(RefusalLog {
            provider: Provider::Claude,
            answer: "",
            account: None,
            cause: None,
            window: None,
            reserve: None,
            remaining: None,
            retry_at: None,
            promo: false,
            reasons: self.details,
        });
    }

    pub(crate) fn log(response: &mut Response) {
        if let Some(log) = RefusalLog::take(response, Provider::Claude) {
            tracing::warn!(provider = "claude", status = response.status().as_u16(), reasons = %log.reasons, "Quota Baton refused request");
        }
    }
}

fn claude_details(
    korean: bool,
    accounts: Option<&[&Account]>,
    rejections: &BTreeMap<String, &'static str>,
    until: &BTreeMap<String, DateTime<Utc>>,
    reserves: &BTreeMap<String, (DateTime<Utc>, ReserveBlock)>,
) -> String {
    use std::fmt::Write;
    let local = |en, ko| if korean { ko } else { en };
    let Some(accounts) = accounts else {
        return local(
            "Could not read the account list. Check the Quota Baton log and retry. [gate=store_error]",
            "계정 목록을 읽을 수 없습니다. Quota Baton 로그를 확인한 뒤 다시 시도하세요. [gate=store_error]",
        ).into();
    };
    let mut details = String::new();
    for a in accounts.iter().take(crate::catalog::MAX_ACCOUNTS) {
        if !details.is_empty() {
            details.push_str("; ");
        }
        let (gate, label, _) = gate_label(rejections.get(&a.id));
        let id = safe_id(&a.id);
        let (en, ko) = claude_gate(gate, label);
        details.push_str(id);
        if let Some(plan) = a.plan.as_deref().filter(|plan| {
            matches!(
                *plan,
                "free"
                    | "plus"
                    | "pro"
                    | "prolite"
                    | "team"
                    | "business"
                    | "enterprise"
                    | "edu"
                    | "max"
            )
        }) {
            let _ = write!(details, " ({plan})");
        }
        let _ = write!(details, " [gate={gate}] {}", local(en, ko));
        if matches!(gate, "reserve" | "internal")
            && let Some((deadline, block)) = reserves.get(&a.id)
        {
            let _ = write!(details, " {}", claude_reserve(korean, block, *deadline));
        } else if let Some(deadline) = until.get(&a.id) {
            let time = local_time(*deadline);
            let _ = if korean {
                write!(details, " 확인된 대기 종료 시각은 {time}입니다.")
            } else {
                write!(details, " An observed hold ends at {time}.")
            };
        }
    }
    if accounts.iter().all(|a| gate_label(rejections.get(&a.id)).2) {
        if !details.is_empty() {
            details.push_str("; ");
        }
        details.push_str(local(
            "Run quota-baton accounts login claude --no-browser.",
            "quota-baton accounts login claude --no-browser 명령을 실행하세요.",
        ));
    }
    details
}

fn claude_gate(gate: &str, fallback: &'static str) -> (&'static str, &'static str) {
    match gate {
        "needs_relogin" => (
            "Sign in to this account again from the Quota Baton tray.",
            "이 계정에 다시 로그인해야 합니다. Quota Baton 트레이에서 다시 로그인하세요.",
        ),
        "credentials" | "selection_credentials" => (
            "Check this account’s sign-in in the Quota Baton tray and sign in again if needed.",
            "Quota Baton 트레이에서 이 계정의 로그인 상태를 확인하고 필요하면 다시 로그인하세요.",
        ),
        "paused" => (
            "Paused. Resume this account in the Quota Baton tray.",
            "일시정지한 계정입니다. Quota Baton 트레이에서 ‘다시 시작’을 누르세요.",
        ),
        "disabled" => (
            "Disabled. Enable this account in the Quota Baton tray.",
            "비활성 계정입니다. Quota Baton 트레이에서 계정을 활성화하세요.",
        ),
        "drain" => (
            "Draining. Turn off drain for this account to accept new sessions.",
            "새 세션 배정이 중지된 계정입니다. 새 세션을 받으려면 이 계정의 드레인 설정을 해제하세요.",
        ),
        "reserve" => (
            "Blocked by the account’s quota reserve.",
            "계정의 사용량 예비분 설정에 걸렸습니다.",
        ),
        "placement_gate" => (
            "Outside the quota thresholds for session placement. Check Routing settings or wait for quota to reset.",
            "세션 배정에 적용되는 사용량 기준을 벗어났습니다. 라우팅 설정을 확인하거나 사용량 한도가 초기화될 때까지 기다리세요.",
        ),
        "catalog_entitlement" | "catalog_lookup" => (
            "The account could not serve the requested model. Check the account’s available models.",
            "이 계정에서 요청한 모델을 사용할 수 없습니다. 계정에서 사용할 수 있는 모델을 확인하세요.",
        ),
        "quota" | "quota_health" | "health_quota" => (
            "Quota limit reached. Retry after the limit resets.",
            "사용량 한도에 도달했습니다. 한도가 초기화된 뒤 다시 시도하세요.",
        ),
        "runtime_eligibility_or_cooling" | "runtime_unavailable" | "runtime_blocked" => (
            "Temporarily unavailable. Check this account’s status in the Quota Baton tray before retrying.",
            "계정을 지금 사용할 수 없습니다. Quota Baton 트레이에서 계정 상태를 확인한 뒤 다시 시도하세요.",
        ),
        "runtime_probe" => (
            "Quota Baton is checking this account’s sign-in. Retry shortly.",
            "Quota Baton이 이 계정의 로그인 상태를 확인 중입니다. 잠시 후 다시 시도하세요.",
        ),
        "rate" => (
            "This account reached a request rate limit. Retry after the hold ends.",
            "계정의 요청 빈도 제한에 도달했습니다. 대기 시간이 지난 뒤 다시 시도하세요.",
        ),
        "strict_anchor" | "pin_evidence" | "routing_policy" => (
            "Session routing rules restrict this account. Check the session’s Routing settings.",
            "세션 라우팅 규칙으로 이 계정을 사용할 수 없습니다. 세션의 라우팅 설정을 확인하세요.",
        ),
        "move_guard" | "return_guard" | "rebind_guard" => (
            "A routing guard delayed the account change. Retry shortly.",
            "라우팅 보호 규칙으로 계정 전환이 지연되었습니다. 잠시 후 다시 시도하세요.",
        ),
        "retry_exclusion" | "reconnect_exclusion" => (
            "This account was excluded from the current retry. Start a new attempt.",
            "이번 재시도에서 제외된 계정입니다. 요청을 다시 보내세요.",
        ),
        "retry_limit" => (
            "The request reached its retry limit. Start a new attempt.",
            "요청의 재시도 횟수가 한도에 도달했습니다. 요청을 다시 보내세요.",
        ),
        _ => (
            fallback,
            "이 계정을 선택하지 못했습니다. Quota Baton 트레이에서 계정 상태를 확인하세요.",
        ),
    }
}

fn local_time(time: DateTime<Utc>) -> String {
    time.with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M:%S %:z")
        .to_string()
}

fn claude_reserve(korean: bool, block: &ReserveBlock, deadline: DateTime<Utc>) -> String {
    let setting = if block.weekly {
        "reserve_7d"
    } else {
        "reserve_5h"
    };
    let reserve = block.reserve;
    let window = block.window();
    let when = match (block.cause, block.reset_at) {
        (ReserveCause::Crossed, Some(reset)) => {
            let earlier = (deadline < reset).then(|| local_time(deadline));
            let reset = local_time(reset);
            match (korean, earlier) {
                (true, Some(time)) => {
                    format!(" {time}에 다시 시도할 수 있습니다. 한도 초기화 시각은 {reset}입니다.")
                }
                (true, None) => format!(" 한도 초기화 시각은 {reset}입니다."),
                (false, Some(time)) => format!(" Retry at {time}. The window resets at {reset}."),
                (false, None) => format!(" The window resets at {reset}."),
            }
        }
        (ReserveCause::Full, _) => String::new(),
        _ => {
            let time = local_time(deadline);
            if korean {
                format!(" 사용량을 다시 확인할 수 있는 시각은 {time}입니다.")
            } else {
                format!(" Retry the usage check after {time}.")
            }
        }
    };
    let remaining = match (block.cause, block.remaining.filter(|v| v.is_finite())) {
        (ReserveCause::Missing, _) => {
            local_reserve_evidence(korean, ", usage reading unavailable", ", 사용량 확인 불가")
        }
        (ReserveCause::Stale, _) => local_reserve_evidence(
            korean,
            ", usage reading out of date",
            ", 사용량 확인값이 오래됨",
        ),
        (ReserveCause::Expired, _) => local_reserve_evidence(
            korean,
            ", waiting for readings after reset",
            ", 한도 초기화 후 사용량 확인 대기 중",
        ),
        (ReserveCause::Crossed, Some(remaining)) if korean => {
            format!(", 남은 사용량 {remaining:.1}%")
        }
        (ReserveCause::Crossed, Some(remaining)) => format!(", {remaining:.1}% left"),
        _ => String::new(),
    };
    if korean {
        format!(
            "{window} 예비분 {reserve}%{remaining}.{when} 즉시 사용하려면 트레이에서 이 계정의 {setting} 값을 낮추세요."
        )
    } else {
        format!(
            "{window} reserve {reserve}%{remaining}.{when} Lower {setting} for this account in the tray to use it sooner."
        )
    }
}

fn local_reserve_evidence(korean: bool, en: &str, ko: &str) -> String {
    if korean { ko } else { en }.to_owned()
}

/// D41/B': name the reserve, its window and reset, and how to release it.
pub(crate) fn reserve_sentence(
    account: &str,
    block: &crate::accounts::health::ReserveBlock,
    until: DateTime<Utc>,
    message: &str,
) -> String {
    let setting = if block.weekly {
        "reserve_7d"
    } else {
        "reserve_5h"
    };
    let when = match (block.cause, block.reset_at) {
        (crate::accounts::health::ReserveCause::Crossed, Some(reset)) if reset > Utc::now() => {
            format!(
                "the {} window resets at {}",
                block.window(),
                reset.to_rfc3339()
            )
        }
        _ => format!("usage is checked again; retry after {}", until.to_rfc3339()),
    };
    format!(
        "{message}; {account} keeps its {setting} reserve of {}% ({}), so it takes no new requests: {when}. To release it sooner, lower its Keep unused amount under Accounts in the quota-baton app (or {setting} in config.toml)",
        block.reserve,
        block.detail()
    )
}

struct Row<'a> {
    id: &'a str,
    plan: Option<&'a str>,
    login_reason: Option<&'a str>,
}

fn safe_id(id: &str) -> &str {
    if !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        id
    } else {
        "<invalid-id>"
    }
}

pub(super) fn format_accounts(
    provider: Provider,
    model: Option<&str>,
    accounts: Option<&[Account]>,
    rejections: &BTreeMap<String, &'static str>,
    until: &BTreeMap<String, DateTime<Utc>>,
) -> String {
    let rows = accounts.map(|accounts| {
        accounts
            .iter()
            .filter(|a| a.provider == provider)
            .map(|a| Row {
                id: &a.id,
                plan: a.plan.as_deref(),
                login_reason: match &a.health {
                    Health::NeedsRelogin { reason, .. } => Some(reason.as_str()),
                    _ => None,
                },
            })
            .collect::<Vec<_>>()
    });
    format_rows(provider, model, rows.as_deref(), rejections, until)
}

// Every returned label and gate is closed. Unknown labels (even &'static str)
// are not echoed, and missing labels never become a guessed health/policy gate.
fn gate_label(gate: Option<&&'static str>) -> (&'static str, &'static str, bool) {
    match gate.copied() {
        Some("catalog_entitlement") => (
            "catalog_entitlement",
            "model not in its catalog or entitlement rejected",
            false,
        ),
        Some("disabled") => ("disabled", "disabled by user", false),
        Some("paused") => ("paused", "paused by user", false),
        Some("drain") => ("drain", "draining", false),
        Some("needs_relogin") => ("needs_relogin", "needs re-login", true),
        Some("credentials") => ("credentials", "no usable login credentials", true),
        Some("selection_credentials") => (
            "selection_credentials",
            "credential selection refused",
            false,
        ),
        Some("retry_exclusion") => ("retry_exclusion", "excluded for this retry", false),
        Some("retry_limit") => ("retry_limit", "request retry limit reached", false),
        Some("runtime_unavailable") => ("runtime_unavailable", "runtime unavailable", false),
        Some("assignability") => ("assignability", "not assignable", false),
        Some("catalog_lookup") => ("catalog_lookup", "catalog lookup refused", false),
        Some("strict_anchor") => ("strict_anchor", "strict account anchor", false),
        Some("reserve") => (
            "reserve",
            "C7.5 reserve reached (reserve_5h/reserve_7d in config.toml)",
            false,
        ),
        Some("runtime_eligibility_or_cooling") => (
            "runtime_eligibility_or_cooling",
            "runtime eligibility or cooling hold",
            false,
        ),
        Some("outside_use_destination") => (
            "outside_use_destination",
            "destination in outside use",
            false,
        ),
        Some("outside_use_state_unknown") => (
            "outside_use_state_unknown",
            "outside-use record unavailable",
            false,
        ),
        Some("discretionary_target") => (
            "discretionary_target",
            "discretionary target refused",
            false,
        ),
        Some("placement_gate") => ("placement_gate", "placement refused", false),
        Some("placement_room_partition") => (
            "placement_room_partition",
            "placement room partition",
            false,
        ),
        Some("overload_target_partition") => (
            "overload_target_partition",
            "overload target partition",
            false,
        ),
        Some("placement_pacing") => ("placement_pacing", "placement pacing", false),
        Some("placement_load_partition") => (
            "placement_load_partition",
            "placement load partition",
            false,
        ),
        Some("placement_evidence_partition") => (
            "placement_evidence_partition",
            "placement evidence partition",
            false,
        ),
        Some("return_guard") => ("return_guard", "account return guard", false),
        Some("capacity_preferred_source") => (
            "capacity_preferred_source",
            "capacity preferred source",
            false,
        ),
        Some("rebind_source") => ("rebind_source", "rebind source refused", false),
        Some("rebind_guard") => ("rebind_guard", "rebind guard", false),
        Some("rebind_move_proof") => ("rebind_move_proof", "rebind move proof refused", false),
        Some("rebind_permit") => ("rebind_permit", "rebind permit refused", false),
        Some("selection_evidence") => ("selection_evidence", "selection evidence refused", false),
        Some("admission_source") => ("admission_source", "admission source refused", false),
        Some("pin_evidence") => ("pin_evidence", "pin evidence refused", false),
        Some("store_evidence") => ("store_evidence", "store evidence refused", false),
        Some("failure_evidence") => ("failure_evidence", "failure evidence refused", false),
        Some("dispatch_admission") => ("dispatch_admission", "dispatch admission refused", false),
        Some("binding_capacity") => ("binding_capacity", "binding capacity", false),
        Some("runtime_probe") => ("runtime_probe", "authentication probe pending", false),
        Some("runtime_blocked") => ("runtime_blocked", "runtime blocked", false),
        Some("reconnect_exclusion") => {
            ("reconnect_exclusion", "excluded for this reconnect", false)
        }
        Some("socket_capacity") => ("socket_capacity", "socket capacity", false),
        Some("source_socket_capacity") => {
            ("source_socket_capacity", "source socket capacity", false)
        }
        Some("routing_policy") => ("routing_policy", "routing policy", false),
        Some("move_guard") => ("move_guard", "routing move guard", false),
        Some("placement_cap") => ("placement_cap", "placement capacity", false),
        Some("outside_use") => ("outside_use", "outside use", false),
        Some("native_eligibility") => ("native_eligibility", "native eligibility refused", false),
        Some("plan_excluded") => ("plan_excluded", "plan excluded", false),
        Some("quota") => ("quota", "quota limited", false),
        Some("quota_health") => ("quota_health", "quota health hold", false),
        Some("health_quota") => ("health_quota", "quota health hold", false),
        Some("rate") => ("rate", "rate limited", false),
        Some("auth") => ("auth", "authentication hold", false),
        Some("permission") => ("permission", "permission hold", false),
        Some("payment") => ("payment", "payment hold", false),
        Some("store_error") => ("store_error", "account store hold", false),
        Some("link_stale") => ("link_stale", "linked credentials stale", false),
        _ => ("internal", "selection refused (internal)", false),
    }
}

fn login_label(reason: &str) -> &'static str {
    match reason {
        "token_revoked" => "token revoked",
        "refresh_token_invalidated" => "refresh token invalidated",
        "refresh_token_reused" => "refresh token reused",
        "refresh_token_expired" => "refresh token expired",
        "refresh_token_revoked" => "refresh token revoked",
        "invalid_grant" => "invalid grant",
        "token_endpoint_401" => "token endpoint rejected login",
        _ => "login unusable",
    }
}

fn format_rows(
    provider: Provider,
    model: Option<&str>,
    rows: Option<&[Row<'_>]>,
    rejections: &BTreeMap<String, &'static str>,
    until: &BTreeMap<String, DateTime<Utc>>,
) -> String {
    use std::fmt::Write;
    // Preserve the historical empty-pool response exactly, including when the
    // caller knows a model. A failed store read is not an empty pool.
    if rows.is_some_and(|rows| rows.is_empty()) {
        return format!(
            "quota-baton: no usable {0} account — run quota-baton accounts login {0} --no-browser",
            provider.as_str()
        );
    }
    let target = match model {
        Some(m) if crate::catalog::valid_model_id(m) => m,
        Some(_) => "the requested model (invalid model identifier)",
        None => "the request",
    };
    let mut message = format!(
        "quota-baton: no usable {} account for {target} now",
        provider.as_str()
    );
    let Some(rows) = rows else {
        message.push_str(" — selection refused (internal): account list unavailable");
        return message;
    };
    // Check every row, including omitted rows; never infer login failure from
    // stored health or missing gate evidence. Successful empty lists qualify.
    let login_only = rows.iter().all(|r| gate_label(rejections.get(r.id)).2);
    const MAX_ROWS: usize = 16;
    for (index, row) in rows.iter().take(MAX_ROWS).enumerate() {
        message.push_str(if index == 0 { " — " } else { "; " });
        message.push_str(safe_id(row.id));
        if let Some(plan) = row.plan {
            let plan = match plan {
                "free" | "plus" | "pro" | "prolite" | "team" | "business" | "enterprise"
                | "edu" | "max" => plan,
                _ => "unknown plan",
            };
            let _ = write!(message, " ({plan})");
        }
        let (gate, label, login) = gate_label(rejections.get(row.id));
        let _ = write!(message, ": {label} [gate={gate}]");
        if login && let Some(reason) = row.login_reason {
            let _ = write!(message, " ({})", login_label(reason));
        }
        // This is supplementary observed metadata, never a replacement gate.
        if let Some(until) = until.get(row.id) {
            let _ = write!(message, "; cooling/limited until {}", until.to_rfc3339());
        }
    }
    if rows.len() > MAX_ROWS {
        let _ = write!(message, "; {} more accounts omitted", rows.len() - MAX_ROWS);
    }
    if login_only {
        let _ = write!(
            message,
            " — run quota-baton accounts login {} --no-browser",
            provider.as_str()
        );
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_refusal_reports_distinct_gates_and_keeps_private_fields_out() {
        let mut reserve = crate::accounts::health::tests::fixture();
        reserve.provider = Provider::Claude;
        reserve.id = "cl-reserve".into();
        reserve.email = "private@example.test".into();
        reserve.plan = Some("private-plan".into());
        let mut login = reserve.clone();
        login.id = "cl-login".into();
        let mut placement = reserve.clone();
        placement.id = "cl-placement".into();
        let mut unknown = reserve.clone();
        unknown.id = "unsafe\naccount".into();
        let accounts = [reserve, login, placement, unknown];
        let gates = BTreeMap::from([
            ("cl-reserve".into(), "reserve"),
            ("cl-login".into(), "needs_relogin"),
            ("cl-placement".into(), "placement_gate"),
            ("unsafe\naccount".into(), "private-gate"),
        ]);
        let reset = Utc::now() + Duration::hours(2);
        let block = ReserveBlock {
            weekly: true,
            cause: ReserveCause::Crossed,
            remaining: Some(70.0),
            reserve: 70,
            reset_at: Some(reset),
            observed: true,
        };
        let reserves = BTreeMap::from([("cl-reserve".into(), (reset, block))]);
        let rows = accounts.iter().collect::<Vec<_>>();
        for korean in [false, true] {
            let details = claude_details(korean, Some(&rows), &gates, &BTreeMap::new(), &reserves);
            assert!(details.contains("cl-reserve [gate=reserve]"));
            assert!(details.contains("cl-login [gate=needs_relogin]"));
            assert!(details.contains("cl-placement [gate=placement_gate]"));
            assert!(details.contains("<invalid-id> [gate=internal]"));
            assert!(details.contains(&local_time(reset)));
            assert!(details.contains("reserve_7d"));
            assert!(details.contains(if korean {
                "남은 사용량 70.0%"
            } else {
                "70.0% left"
            }));
            assert!(!details.contains("accounts login"));
            assert!(!details.contains("private"));
            assert!(!details.contains('\n'));
        }
        let refusal = ClaudeRefusal::new(
            Some("synthetic-model"),
            Some(&accounts),
            &gates,
            &BTreeMap::new(),
            &reserves,
        );
        assert!(refusal.message.contains("synthetic-model"));
        assert!(!refusal.details.contains("synthetic-model"));
    }

    /// D44 T7: every cause, window and kind gives a promo Codex keeps:
    /// visible ASCII, at most 400 bytes, no trailing `.` or `,`, independent
    /// of the PC language, and an unsafe id is never echoed.
    #[test]
    fn d44_codex_promo_is_ascii_bounded_for_every_cause() {
        let long = "x".repeat(64);
        let reset = Utc::now() + Duration::hours(2);
        for cause in [
            ReserveCause::Crossed,
            ReserveCause::Stale,
            ReserveCause::Missing,
            ReserveCause::Expired,
        ] {
            for weekly in [false, true] {
                let block = ReserveBlock {
                    weekly,
                    cause,
                    remaining: (cause != ReserveCause::Missing).then_some(99.6),
                    reserve: 100,
                    reset_at: Some(reset),
                    observed: cause != ReserveCause::Missing,
                };
                for kind in [
                    PromoKind::Reserve,
                    PromoKind::MoveGuard,
                    PromoKind::Strict,
                    PromoKind::Limit,
                ] {
                    let label = format!("{cause:?} weekly={weekly} {kind:?}");
                    // The builder has no language input (its signature takes
                    // none), so a Korean PC gives the same bytes; the second
                    // call checks it is deterministic.
                    assert_eq!(
                        codex_promo(kind, &long, Some(&block)),
                        codex_promo(kind, &long, Some(&block))
                    );
                    {
                        let promo = codex_promo(kind, &long, Some(&block)).expect(&label);
                        assert!(promo.len() <= 400, "{label}: {}", promo.len());
                        assert!(promo.bytes().all(|b| (0x20..=0x7e).contains(&b)), "{label}");
                        assert!(!promo.ends_with(['.', ',']), "{label}");
                        assert!(promo.starts_with("quota-baton: "), "{label}");
                        assert!(promo.contains(&long), "{label}");
                        let mut headers = axum::http::HeaderMap::new();
                        headers.insert(
                            "x-codex-promo-message",
                            axum::http::HeaderValue::from_str(&promo).unwrap(),
                        );
                        codex_render(&headers);
                        if kind != PromoKind::Limit {
                            let window = if weekly { "weekly" } else { "5-hour" };
                            assert!(promo.contains(window), "{label}: {promo}");
                            assert!(
                                promo.contains(
                                    "Keep unused amount under Accounts in the quota-baton app"
                                ),
                                "{label}"
                            );
                        }
                        match cause {
                            ReserveCause::Crossed if kind != PromoKind::Limit => assert!(
                                promo.contains("100% of its")
                                    && promo.contains("100% you reserved"),
                                "{label}: {promo}"
                            ),
                            ReserveCause::Stale if kind != PromoKind::Limit => {
                                assert!(promo.contains("usage reading is out of date"))
                            }
                            ReserveCause::Missing if kind != PromoKind::Limit => {
                                assert!(promo.contains("no usage reading yet"))
                            }
                            ReserveCause::Expired if kind != PromoKind::Limit => {
                                assert!(promo.contains("no usage reading since its reset"))
                            }
                            _ => {}
                        }
                    }
                }
                for kind in [PromoKind::Reserve, PromoKind::Strict] {
                    let promo = codex_promo(kind, "bad id\n\u{d55c}", Some(&block)).unwrap();
                    assert!(promo.contains("<invalid-id>"), "{promo}");
                }
            }
        }
        // The rendered incident line (cx-39db1e, weekly 70% left, reserve 70%).
        let block = ReserveBlock {
            weekly: true,
            cause: ReserveCause::Crossed,
            remaining: Some(70.0),
            reserve: 70,
            reset_at: Some(reset),
            observed: true,
        };
        assert_eq!(
            codex_promo(PromoKind::Reserve, "cx-39db1e", Some(&block)).unwrap(),
            "quota-baton: account cx-39db1e has 70% of its weekly quota left, at or below the 70% you reserved, and no other Codex account can take this conversation. To use it now, lower its weekly Keep unused amount under Accounts in the quota-baton app"
        );
        assert!(codex_promo(PromoKind::Reserve, "cx-39db1e", None).is_none());
        assert_eq!(
            codex_promo(PromoKind::Limit, "cx-39db1e", None).unwrap(),
            "quota-baton: account cx-39db1e reached its usage limit and no other Codex account can take this conversation"
        );
    }

    #[test]
    fn r32_login_hint_requires_all_actual_gates_or_known_empty_list() {
        let rows = [
            Row {
                id: "cx-a",
                plan: None,
                login_reason: Some("token_revoked"),
            },
            Row {
                id: "cx-b",
                plan: None,
                login_reason: Some("secret@example.test"),
            },
        ];
        let mut gates = BTreeMap::from([
            ("cx-a".into(), "needs_relogin"),
            ("cx-b".into(), "needs_relogin"),
        ]);
        let message = format_rows(
            Provider::Codex,
            Some("gpt-6.2-sol"),
            Some(&rows),
            &gates,
            &BTreeMap::new(),
        );
        assert!(message.contains("needs re-login [gate=needs_relogin] (token revoked)"));
        assert!(message.contains("login unusable"));
        assert!(!message.contains("secret"));
        assert!(message.contains("accounts login codex"));
        assert!(message.starts_with("quota-baton: no usable codex account"));
        assert_eq!(
            format_rows(
                Provider::Codex,
                Some("gpt-6.2-sol"),
                Some(&[]),
                &gates,
                &BTreeMap::new()
            ),
            "quota-baton: no usable codex account — run quota-baton accounts login codex --no-browser"
        );
        gates.insert("cx-b".into(), "disabled");
        assert!(
            !format_rows(Provider::Codex, None, Some(&rows), &gates, &BTreeMap::new())
                .contains("accounts login")
        );
        assert!(
            format_rows(Provider::Codex, None, Some(&[]), &gates, &BTreeMap::new())
                .contains("accounts login")
        );
        assert!(
            !format_rows(Provider::Codex, None, None, &gates, &BTreeMap::new())
                .contains("accounts login")
        );
    }

    #[test]
    fn r32_entitled_limited_account_uses_supplied_operational_deadline_and_real_gate() {
        let rows = [
            Row {
                id: "cx-763c46",
                plan: Some("prolite"),
                login_reason: None,
            },
            Row {
                id: "cx-9f1af8",
                plan: Some("free"),
                login_reason: None,
            },
        ];
        let gates = BTreeMap::from([
            ("cx-763c46".into(), "runtime_eligibility_or_cooling"),
            ("cx-9f1af8".into(), "catalog_entitlement"),
        ]);
        let until = DateTime::parse_from_rfc3339("2026-11-19T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let deadlines = BTreeMap::from([("cx-763c46".into(), until)]);
        let message = format_rows(
            Provider::Codex,
            Some("gpt-6.2-sol"),
            Some(&rows),
            &gates,
            &deadlines,
        );
        assert!(message.contains("for gpt-6.2-sol now"));
        assert!(message.contains("cx-763c46 (prolite): runtime eligibility or cooling hold [gate=runtime_eligibility_or_cooling]; cooling/limited until 2026-11-19T09:00:00+00:00"));
        assert!(message.contains("cx-9f1af8 (free): model not in its catalog"));
        assert_eq!(message.matches("cooling/limited until").count(), 1);
        assert!(!message.contains("accounts login"));
    }

    #[test]
    fn r32_non_entitled_rows_preserve_actual_gates_and_never_guess_unknown_gates() {
        let rows = [Row {
            id: "cx-free",
            plan: Some("free"),
            login_reason: None,
        }];
        let gates = BTreeMap::from([("cx-free".into(), "catalog_entitlement")]);
        let message = format_rows(
            Provider::Codex,
            Some("gpt-6.1-sol"),
            Some(&rows),
            &gates,
            &BTreeMap::new(),
        );
        assert!(message.contains("cx-free (free): model not in its catalog"));
        assert!(message.contains("[gate=catalog_entitlement]"));
        assert!(!message.contains("accounts login"));
        for gate in [
            "retry_exclusion",
            "runtime_unavailable",
            "selection_credentials",
            "disabled",
            "paused",
            "needs_relogin",
            "drain",
            "assignability",
            "catalog_lookup",
            "catalog_entitlement",
            "strict_anchor",
            "runtime_eligibility_or_cooling",
            "outside_use_destination",
            "outside_use_state_unknown",
            "discretionary_target",
            "placement_gate",
            "placement_room_partition",
            "overload_target_partition",
            "placement_pacing",
            "placement_cap",
            "placement_load_partition",
            "placement_evidence_partition",
            "return_guard",
            "capacity_preferred_source",
            "socket_capacity",
            "rebind_source",
            "rebind_guard",
            "rebind_move_proof",
            "rebind_permit",
            "selection_evidence",
            "admission_source",
            "pin_evidence",
            "store_evidence",
            "failure_evidence",
            "dispatch_admission",
            "binding_capacity",
            "routing_policy",
            "move_guard",
        ] {
            let gates = BTreeMap::from([("cx-free".into(), gate)]);
            let message = format_rows(
                Provider::Codex,
                Some("gpt-6.1-sol"),
                Some(&rows),
                &gates,
                &BTreeMap::new(),
            );
            assert!(message.contains(&format!("[gate={gate}]")), "{message}");
            assert!(!message.contains("[gate=internal]"), "{gate}");
        }
        for gates in [
            BTreeMap::new(),
            BTreeMap::from([("cx-free".into(), "untrusted-secret")]),
        ] {
            let message = format_rows(Provider::Codex, None, Some(&rows), &gates, &BTreeMap::new());
            assert!(message.contains("selection refused (internal) [gate=internal]"));
            assert!(!message.contains("untrusted-secret"));
            assert!(!message.contains("accounts login"));
        }
        let mut many: Vec<_> = (0..16)
            .map(|_| Row {
                id: "cx-login",
                plan: Some("secret@example.test"),
                login_reason: None,
            })
            .collect();
        many.push(Row {
            id: "cx-hidden",
            plan: None,
            login_reason: None,
        });
        let gates = BTreeMap::from([
            ("cx-login".into(), "needs_relogin"),
            ("cx-hidden".into(), "placement_cap"),
        ]);
        let message = format_rows(Provider::Codex, None, Some(&many), &gates, &BTreeMap::new());
        assert!(message.contains("1 more accounts omitted"));
        assert!(!message.contains("accounts login"));
        assert!(!message.contains("secret"));
        assert!(message.len() < 8192);
    }
}
