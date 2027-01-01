//! Read-only preview and a single, durably fenced POST. Never enters retry loops.
use super::*;
use crate::reset_credits::{self as reset, Error, Preview, model};
use qb_proto::{reset_credit_action::*, reset_credits::*};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(super) mod automation;
mod claude;

struct Verified {
    account: Account,
    tokens: crate::accounts::Tokens,
    inventory: ResetCreditInventory,
    grant: ResetCreditGrant,
    valid_until: DateTime<Utc>,
    automatic: Option<automation::Ticket>,
}

const DETAILS: &str = "/backend-api/wham/rate-limit-reset-credits";
const PREVIEW_SECONDS: i64 = 60;

// Written BEFORE dispatch. A crash/cancel/timeout can only leave Unknown, never
// a permission to repeat. No access/refresh token or provider body is persisted.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fence {
    version: u8,
    identity: String,
    grant: String,
    request: String,
    outcome: ResetCreditOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude: Option<claude::Witness>,
    // 다음 장을 사용하다 중단돼도 이전 장의 사용 확인은 만료 시각까지 보존한다.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    spent: std::collections::BTreeMap<String, DateTime<Utc>>,
}

impl Fence {
    // 공급자 목록 갱신이 늦어도 이미 쓴 장이 우선 배정 근거로 되살아나지 않게 한다.
    fn guard_cached(&self, account: &Account, inv: &mut ResetCreditInventory) {
        if account.provider == Provider::Codex
            && (self.outcome == ResetCreditOutcome::Unknown
                || self.identity != account.identity.canonical_key()
                || inv.grants.iter().any(|grant| {
                    grant.status == ResetCreditStatus::Available
                        && self.spent_codex(account, &grant.id)
                }))
        {
            inv.state = ResetCreditState::Stale;
            inv.refusal = Some(ResetCreditRefusal::Stale);
        }
    }

    fn spent_codex(&self, account: &Account, grant: &str) -> bool {
        account.provider == Provider::Codex
            && ((self.grant == grant
                && matches!(
                    self.outcome,
                    ResetCreditOutcome::Reset | ResetCreditOutcome::AlreadyRedeemed
                ))
                || self
                    .spent
                    .contains_key(&format!("{:x}", Sha256::digest(grant.as_bytes()))))
    }
}

// Process-local authority captured before the confirmed Claude mutation.
// It is never reconstructed from a durable Unknown fence after restart.
struct ClaudeResetRecovery {
    expected: Account,
    origin: crate::account_runtime::ReportOrigin,
    cleared: BTreeSet<String>,
}

fn claude_reset_quota_window(window: &str) -> Option<&'static str> {
    // Only the four windows actually parsed by quota::parse::CLAUDE_WINDOWS.
    // A reset-only key (including omelette) cannot invent a native quota scope.
    match window {
        "five_hour" => Some("5h"),
        "seven_day" => Some("7d"),
        "seven_day_opus" => Some("7d_oi"),
        "seven_day_sonnet" => Some("7d_sonnet"),
        _ => None,
    }
}

#[derive(Serialize)]
struct RedemptionRequest<'a> {
    redeem_request_id: &'a str,
    credit_id: &'a str,
}

impl UsagePoller {
    pub(crate) async fn close_reset_credits(&self) {
        self.reset_credits.close().await;
    }
    // 배정 경로에서는 네트워크나 디스크를 읽지 않는다. 목록이 불완전하면 우선권이 없다.
    pub(crate) fn boost_existing(&self, id: &str) -> bool {
        self.store.quota_policy(id).boost_existing
    }

    pub(crate) fn boost_deadline(&self, a: &Account, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let policy = self.store.quota_policy(&a.id);
        let deadline = if policy.boost_expiry && a.provider == Provider::Codex {
            let inventory = self.reset_credit_cached(&a.id, a.provider);
            let grant = model::choose(&inventory, now).ok()?;
            let ResetCreditExpiry::At { at } = &grant.expires_at else {
                return None;
            };
            at.parse::<DateTime<Utc>>()
                .ok()?
                .checked_sub_signed(chrono::Duration::minutes(5))?
        } else if !policy.boost_expiry && policy.boost_until > 0 {
            DateTime::from_timestamp(policy.boost_until, 0)?
        } else {
            return None;
        };
        if deadline <= now {
            return None;
        }
        Some(deadline)
    }

    pub(crate) fn boost_runout(
        &self,
        a: &Account,
        quota: Option<&Value>,
        now: DateTime<Utc>,
        changed: Option<DateTime<Utc>>,
    ) -> Option<(i64, i64)> {
        let forecast = self
            .obs
            .dashboard()
            .try_placement_usage_forecast(&a.id, now, changed)?;
        Self::runout_bounds(a, quota?, &forecast, now)
    }

    pub(in crate::quota) fn runout_bounds(
        a: &Account,
        quota: &Value,
        forecast: &crate::usage_forecast::AccountUsageForecast,
        now: DateTime<Utc>,
    ) -> Option<(i64, i64)> {
        Self::pace_windows(a, quota, forecast, now).map(|(bounds, _)| bounds)
    }

    /// 전역 속도와 개별 소진 예측에서 같은 회차만 쓴다.
    pub(crate) fn pace_windows(
        a: &Account,
        quota: &Value,
        forecast: &crate::usage_forecast::AccountUsageForecast,
        now: DateTime<Utc>,
    ) -> Option<((i64, i64), bool)> {
        Self::window_bounds(a, quota, forecast, now, true)
    }

    /// 배정은 초기화까지만 내다본다. 밸런스는 같은 회차의 남은 양을 쓰는 데
    /// 필요한 시간도 비교한다. 초기화 시각에 잘라 버리면 마감에 맞는 것처럼 보인다.
    pub(crate) fn balance_bounds(
        a: &Account,
        quota: &Value,
        forecast: &crate::usage_forecast::AccountUsageForecast,
        now: DateTime<Utc>,
    ) -> Option<(i64, i64)> {
        Self::window_bounds(a, quota, forecast, now, false).map(|(bounds, _)| bounds)
    }

    fn window_bounds(
        a: &Account,
        quota: &Value,
        forecast: &crate::usage_forecast::AccountUsageForecast,
        now: DateTime<Utc>,
        cap_at_reset: bool,
    ) -> Option<((i64, i64), bool)> {
        if forecast.truncated && !forecast.windows.iter().any(|w| w.truncated) {
            return None;
        }
        let mut lower = i64::MAX;
        let mut upper = i64::MAX;
        let mut short_only = i64::MAX;
        let mut seen = BTreeSet::new();
        for row in quota["windows"].as_array()? {
            let Some(weekly) = crate::bindings::account_window(a.provider, row) else {
                continue;
            };
            let name = row["name"].as_str()?;
            if !seen.insert(name) {
                return None;
            }
            let w = forecast.windows.iter().find(|f| f.name == name)?;
            let rate = w.recent_pct_per_hour?;
            let raw_reset = row["reset_at"].as_str()?.parse::<DateTime<Utc>>().ok()?;
            let reset = raw_reset.min(w.reset_at?);
            let changing = w
                .secondary_recent
                .as_ref()
                .map_or(w.changing, |r| r.changing);
            // 표본 압축은 가장 오래된 경계와 마지막 실측을 보존한다. 배정 순위에서만
            // 최근 속도의 절반부터 두 배까지 비교한다. 보호 하한은 이 값으로 해제하지 않는다.
            let spread = if changing || w.truncated { 2.0 } else { 1.0 };
            if w.observed_at > now
                || now - w.observed_at > chrono::Duration::minutes(5)
                || row["observed_at"].as_str()?.parse::<DateTime<Utc>>().ok()? != w.observed_at
                || (raw_reset - w.reset_at?).abs() > chrono::Duration::seconds(1)
                || row["used_pct"].as_f64()? != w.used_pct
                || !(0.0..=100.0).contains(&w.used_pct)
                || reset <= now
                || w.awaiting_usage
                || !rate.is_finite()
                || rate <= 0.0
            {
                return None;
            }
            let floor = if weekly { a.reserve_7d } else { a.reserve_5h };
            let left = 100.0 - w.used_pct - f64::from(floor);
            if left <= 0.0 {
                return None;
            }
            // 백분율 반올림과 관측 지연을 감안한다. 배정은 초기화 시각까지만 비교한다.
            let horizon = (reset - now).num_seconds();
            // 최근 속도의 분모에는 마지막 관측 뒤의 공백도 있다. 빨리 소진되는 쪽은
            // 실측 구간의 속도로 복원한 뒤, 공백 중에도 사용이 계속됐다고 본다.
            let start = w.recent_span_start?;
            let measured = (w.observed_at - start).num_milliseconds();
            let span = (now - start).num_milliseconds();
            if measured < 600_000 || span < measured {
                return None;
            }
            let observed_rate = rate * span as f64 / measured as f64;
            if !observed_rate.is_finite() {
                return None;
            }
            let elapsed = ((now - w.observed_at).num_milliseconds() + 999) / 1000;
            let soon = ((left - 1.0).max(0.0) * 3600.0 / observed_rate / spread).floor() as i64;
            let late = ((left + 1.0) * 3600.0 / rate * spread).ceil() as i64;
            let earliest = soon.saturating_sub(elapsed).max(0);
            // 5시간 한도가 소진보다 먼저 초기화된다면 주간 소진까지 남은 시간을
            // 5시간 초기화 시각으로 자르지 않는다. 다음 관측 때 두 창을 다시 계산한다.
            let bound = if cap_at_reset {
                earliest.min(horizon)
            } else {
                earliest
            };
            if !weekly && earliest > horizon {
                short_only = short_only.min(bound);
                continue;
            }
            lower = lower.min(bound);
            // 초기화 전에 확실히 소진되는 창만 감속 근거로 쓴다.
            if late < horizon {
                upper = upper.min(late);
            }
        }
        let skip_short = lower != i64::MAX && short_only != i64::MAX;
        if lower == i64::MAX {
            lower = short_only;
        }
        (!seen.is_empty()).then_some(((lower, upper), skip_short))
    }

    pub(super) async fn poll_boost_inventory(&self, id: &str) {
        let Ok(_guard) = self.reset_credits.admit() else {
            return;
        };
        let Ok(handle) = self.reset_credits.entry(id) else {
            return;
        };
        let Ok(mut entry) = handle.try_lock() else {
            return;
        };
        let now = Utc::now();
        if entry.preview.as_ref().is_some_and(|p| {
            p.wire
                .expires_at
                .parse::<DateTime<Utc>>()
                .is_ok_and(|at| at > now)
        }) || entry.inventory.as_ref().is_some_and(|inv| {
            inv.observed_at
                .as_deref()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .is_some_and(|at| {
                    at <= now
                        && now - at < chrono::Duration::seconds(model::INVENTORY_TTL_SECONDS - 90)
                })
                && (inv.available_count == Some(0) || model::choose(inv, now).is_ok())
        }) {
            return;
        }
        let Ok(_lock) = self.reset_process_lock(id).await else {
            return;
        };
        let Ok((account, tokens)) = self.reset_credentials(id).await else {
            return;
        };
        if account.provider == Provider::Codex
            && self.store.quota_policy(id).boost_expiry
            && let Ok(fence) = self.reset_fence(id, None).await
            && let Ok(mut inventory) = self.reset_details(&account, &tokens).await
        {
            if let Some(fence) = fence {
                fence.guard_cached(&account, &mut inventory);
            }
            entry.inventory = Some(inventory);
        }
    }

    pub(crate) fn reset_credit_cached(
        &self,
        id: &str,
        _provider: Provider,
    ) -> ResetCreditInventory {
        let Ok(entry) = self.reset_credits.entry(id) else {
            return ResetCreditInventory::default();
        };
        let Ok(entry) = entry.try_lock() else {
            return ResetCreditInventory::default();
        };
        let mut value = entry
            .inventory
            .clone()
            .unwrap_or_else(|| reset::inventory(ResetCreditState::Unknown));
        let fresh = value
            .observed_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| {
                let age = Utc::now().signed_duration_since(at);
                age >= chrono::Duration::zero()
                    && age < chrono::Duration::seconds(model::INVENTORY_TTL_SECONDS)
            });
        if value.state == ResetCreditState::Fresh && !fresh {
            value.state = ResetCreditState::Stale;
            value.refusal = Some(ResetCreditRefusal::Stale);
        } else if value.state == ResetCreditState::Fresh {
            value.refusal = model::choose(&value, Utc::now()).err();
        }
        value
    }

    pub(super) fn observe_reset_credit_summary(&self, id: &str, provider: Provider, body: &[u8]) {
        if provider != Provider::Codex {
            return;
        }
        let Ok(entry) = self.reset_credits.entry(id) else {
            return;
        };
        let Ok(mut entry) = entry.try_lock() else {
            return;
        };
        let summary = serde_json::from_slice(body)
            .ok()
            .and_then(|value| model::parse_summary(&value, Utc::now()).ok());
        match (entry.inventory.as_mut(), summary) {
            (Some(old), Some(new))
                if old.available_count == new.available_count
                    && new.state == ResetCreditState::Fresh
                    && model::choose(old, Utc::now()).is_ok() => {}
            (_, Some(new)) if new.state == ResetCreditState::Fresh => entry.inventory = Some(new),
            (Some(old), _) => {
                old.state = ResetCreditState::Stale;
                old.refusal = Some(ResetCreditRefusal::Stale);
            }
            (None, Some(new)) => entry.inventory = Some(new),
            (None, None) => {}
        }
    }

    pub(super) fn stale_reset_credit_inventory(&self, id: &str) {
        if let Ok(entry) = self.reset_credits.entry(id)
            && let Ok(mut entry) = entry.try_lock()
            && let Some(value) = &mut entry.inventory
        {
            value.state = ResetCreditState::Stale;
            value.refusal = Some(ResetCreditRefusal::Stale);
        }
    }

    async fn reset_credentials(
        &self,
        id: &str,
    ) -> Result<(Account, crate::accounts::Tokens), Error> {
        if self.store.writes_stopped() {
            return Err(Error::Unavailable);
        }
        let original = self.load(id).await.map_err(|_| Error::Unavailable)?;
        if !matches!(
            (&original.provider, &original.identity),
            (Provider::Codex, Identity::Codex { .. }) | (Provider::Claude, Identity::Claude { .. })
        ) {
            return Err(Error::Unsupported);
        }
        if !reset_account_allowed(&original) {
            return Err(Error::Ineligible);
        }
        let gates = self.tokens.lock().map_err(|_| Error::Unavailable)?.clone();
        if crate::relay::credentials::is_linked(&original) {
            gates
                .reload_linked(
                    self.store.clone(),
                    self.obs.clone(),
                    id.into(),
                    "before_poll",
                )
                .await
                .map_err(|_| Error::Unavailable)?;
        }
        let (account, tokens) = gates
            .before_request(self.store.clone(), self.obs.clone(), id.into())
            .await
            .map_err(|_| Error::Unavailable)?;
        if !reset_account_allowed(&account) {
            return Err(Error::Ineligible);
        }
        Ok((account, tokens))
    }

    fn reset_request(
        &self,
        account: &Account,
        tokens: &crate::accounts::Tokens,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder, Error> {
        let endpoint = format!(
            "{}{path}",
            self.bases[usize::from(account.provider == Provider::Codex)]
        );
        let url = reqwest::Url::parse(&endpoint).map_err(|_| Error::Unavailable)?;
        // Test builds cannot reach a production redemption host, even with an
        // accidentally loaded real config. The shared HTTP client never redirects.
        if !(if account.provider == Provider::Claude {
            claude::endpoint_allowed(&url)
        } else {
            reset_endpoint_allowed(&url)
        }) {
            return Err(Error::Unavailable);
        }
        // Only the mutating transport overrides reqwest's default protocol-NACK
        // policy. Ordinary relay/poll traffic keeps its incumbent client.
        let client = if method == reqwest::Method::POST {
            redemption_client()?
        } else {
            self.client.clone()
        };
        let seconds = if account.provider == Provider::Claude {
            if method == reqwest::Method::POST {
                25
            } else {
                5
            }
        } else {
            20
        };
        let mut request = client
            .request(method, url)
            .bearer_auth(&tokens.access_token)
            .header("Accept", "application/json")
            .header(
                "User-Agent",
                concat!("quota-baton/", env!("CARGO_PKG_VERSION")),
            )
            .timeout(Duration::from_secs(seconds));
        match &account.identity {
            Identity::Codex { account_id, .. } if account.provider == Provider::Codex => {
                request = request.header("ChatGPT-Account-Id", account_id);
            }
            Identity::Claude { .. } if account.provider == Provider::Claude => {
                request = request.header("anthropic-beta", "oauth-2025-04-20");
            }
            _ => return Err(Error::Unsupported),
        }
        Ok(request)
    }

    async fn reset_details(
        &self,
        account: &Account,
        tokens: &crate::accounts::Tokens,
    ) -> Result<ResetCreditInventory, Error> {
        self.reset_details_at(account, tokens, automation::Time::default())
            .await
    }

    async fn reset_details_at(
        &self,
        account: &Account,
        tokens: &crate::accounts::Tokens,
        time: automation::Time,
    ) -> Result<ResetCreditInventory, Error> {
        let response = self
            .reset_request(
                account,
                tokens,
                reqwest::Method::GET,
                if account.provider == Provider::Claude {
                    claude::DETAILS
                } else {
                    DETAILS
                },
            )?
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        self.check_automation_date(time, &response, &account.id)
            .await?;
        self.claude_read_status(account, tokens, &response).await?;
        let value = reset_body(response).await?;
        let mut inventory = if account.provider == Provider::Claude {
            model::claude::parse_details(&value, time.now())
        } else {
            model::parse_details(&value, time.now())
        }
        .map_err(|_| Error::Unavailable)?;
        inventory.grants.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(inventory)
    }

    async fn reset_usage_snapshot(
        &self,
        account: &Account,
        tokens: &crate::accounts::Tokens,
        time: automation::Time,
    ) -> Result<Value, Error> {
        let response = self
            .reset_request(
                account,
                tokens,
                reqwest::Method::GET,
                claude::usage_path(account.provider),
            )?
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        self.check_automation_date(time, &response, &account.id)
            .await?;
        self.claude_read_status(account, tokens, &response).await?;
        let body = reset_body(response).await?;
        let bytes = serde_json::to_vec(&body).map_err(|_| Error::Unavailable)?;
        super::parse::snapshot(account.provider, &bytes, time.now()).ok_or(Error::Unavailable)
    }

    async fn reset_windows(
        &self,
        account: &Account,
        tokens: &crate::accounts::Tokens,
    ) -> Result<Value, Error> {
        let snapshot = self
            .reset_usage_snapshot(account, tokens, automation::Time::default())
            .await?;
        // Bind the affected window set, not utilization/receipt timestamps:
        // ordinary traffic cannot change what the user agreed to reset.
        let mut names: Vec<_> = snapshot["windows"]
            .as_array()
            .ok_or(Error::Unavailable)?
            .iter()
            .map(|window| window["name"].clone())
            .collect();
        names.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        Ok(Value::Array(names))
    }

    pub(crate) async fn refresh_reset_credits(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<ResetCreditInventory, Error> {
        let admitted = self.reset_credits.admit()?;
        let poller = self.clone();
        let id = id.to_owned();
        crate::boxes::spawn(async move {
            let _admitted = admitted;
            poller.refresh_reset_credits_inner(&id).await
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    async fn refresh_reset_credits_inner(&self, id: &str) -> Result<ResetCreditInventory, Error> {
        let entry = self.reset_credits.entry(id)?;
        let mut entry = entry.try_lock().map_err(|_| Error::Busy)?;
        let _process_lock = self.reset_process_lock(id).await?;
        entry.preview = None;
        let result = async {
            let (account, tokens) = self.reset_credentials(id).await?;
            let mut inventory = self.reset_details(&account, &tokens).await?;
            let fence = self.reset_fence(id, None).await?;
            if let Some(mut fence) = fence {
                if fence.identity != account.identity.canonical_key() {
                    return Err(Error::Unknown);
                }
                if fence.outcome == ResetCreditOutcome::Unknown {
                    // Available/absent is not proof that an uncertain request did
                    // not apply. Only this exact grant's redeemed status resolves it.
                    if if fence.claude.is_some() {
                        claude::settled(&fence, &inventory)
                    } else {
                        inventory
                            .grants
                            .iter()
                            .any(|g| g.id == fence.grant && g.status == ResetCreditStatus::Redeemed)
                    } {
                        let claude_settlement = fence.claude.is_some();
                        fence.outcome = ResetCreditOutcome::AlreadyRedeemed;
                        let settled = inventory.grants.iter().find(|g| g.id == fence.grant);
                        if !claude_settlement
                            && let Some(grant) = settled
                            && let ResetCreditExpiry::At { at } = &grant.expires_at
                            && let Ok(expires) = at.parse::<DateTime<Utc>>()
                            && fence.spent.len() < 96
                        {
                            fence.spent.insert(
                                format!("{:x}", Sha256::digest(grant.id.as_bytes())),
                                expires,
                            );
                        }
                        self.reset_fence(id, Some(fence.clone())).await?;
                        if let Some(grant) = settled {
                            self.finish_manual_plan(&account, &inventory, grant).await;
                        }
                        if claude_settlement {
                            // Positive read-only proof may release old native quota
                            // holds only through another real usage observation.
                            let _ = self.reset_success_usage(&account, None, 0).await;
                        }
                    } else {
                        entry.inventory = Some(inventory);
                        return Err(Error::Unknown);
                    }
                }
                fence.guard_cached(&account, &mut inventory);
            }
            Ok(inventory)
        }
        .await;
        match result {
            Ok(value) => {
                entry.inventory = Some(value.clone());
                Ok(value)
            }
            Err(error) => {
                if let Some(value) = &mut entry.inventory {
                    value.state = ResetCreditState::Stale;
                    value.refusal = Some(ResetCreditRefusal::Stale);
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn preview_reset_credit(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<ResetCreditPreview, Error> {
        self.preview_reset_credit_grant(id, None).await
    }

    pub(crate) async fn preview_reset_credit_grant(
        self: &Arc<Self>,
        id: &str,
        grant_id: Option<String>,
    ) -> Result<ResetCreditPreview, Error> {
        let admitted = self.reset_credits.admit()?;
        let poller = self.clone();
        let id = id.to_owned();
        crate::boxes::spawn(async move {
            let _admitted = admitted;
            poller
                .preview_reset_credit_inner(&id, grant_id.as_deref())
                .await
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    async fn preview_reset_credit_inner(
        &self,
        id: &str,
        grant_id: Option<&str>,
    ) -> Result<ResetCreditPreview, Error> {
        let entry = self.reset_credits.entry(id)?;
        let mut entry = entry.try_lock().map_err(|_| Error::Busy)?;
        let _process_lock = self.reset_process_lock(id).await?;
        entry.preview = None;
        let (account, tokens) = self.reset_credentials(id).await?;
        let prior = self.reset_fence(id, None).await?;
        if prior.as_ref().is_some_and(|f| {
            f.outcome == ResetCreditOutcome::Unknown
                || f.identity != account.identity.canonical_key()
        }) {
            return Err(Error::Unknown);
        }
        let mut inventory = match self.reset_details(&account, &tokens).await {
            Ok(value) => value,
            Err(error) => {
                if let Some(value) = &mut entry.inventory {
                    value.state = ResetCreditState::Stale;
                    value.refusal = Some(ResetCreditRefusal::Stale);
                }
                return Err(error);
            }
        };
        if let Some(fence) = &prior {
            fence.guard_cached(&account, &mut inventory);
            if inventory.state == ResetCreditState::Stale && account.provider == Provider::Codex {
                entry.inventory = Some(inventory);
                return Err(Error::Stale);
            }
        }
        entry.inventory = Some(inventory.clone());
        // Several usable Claude grants have different effects: a recommendation
        // is a highlight, never the user's selection or consumption consent.
        if account.provider == Provider::Claude
            && grant_id.is_none()
            && inventory
                .grants
                .iter()
                .filter(|g| model::claude::choose(&inventory, Some(&g.id), Utc::now()).is_ok())
                .count()
                > 1
        {
            return Err(Error::Ineligible);
        }
        let grant = claude::choose(&inventory, grant_id, Utc::now())
            .map_err(|_| Error::Ineligible)?
            .clone();
        if prior
            .as_ref()
            .is_some_and(|f| f.spent_codex(&account, &grant.id))
        {
            return Err(Error::Stale);
        }
        let windows = self.reset_windows(&account, &tokens).await?;
        let current = self.load(id).await.map_err(|_| Error::Unavailable)?;
        if !same_confirmation_account(&current, &account) {
            return Err(Error::Stale);
        }
        let store = self.store.clone();
        let (label, email) = (account.label.clone(), account.email.clone());
        let (label, email) = crate::boxes::spawn_blocking(move || {
            use crate::private_names::{name_of, on, saved};
            match name_of(&email, &label).filter(|_| on(store.home())) {
                Some(name) => {
                    let hidden = saved(store.home(), &[name]).remove(0);
                    (hidden.clone(), hidden)
                }
                None => (label, email),
            }
        })
        .await
        .map_err(|_| Error::Unavailable)?;
        let wire = ResetCreditPreview {
            account: id.into(),
            label,
            email,
            preview_token: format!("{:032x}", rand::random::<u128>()),
            expires_at: (Utc::now() + chrono::Duration::seconds(PREVIEW_SECONDS)).to_rfc3339(),
            grant,
            inventory,
            effect: if account.provider == Provider::Claude {
                "claude_rate_limits"
            } else {
                "eligible_codex_limits"
            }
            .into(),
        };
        entry.preview = Some(Preview {
            wire: wire.clone(),
            account,
            windows,
        });
        Ok(wire)
    }

    pub(crate) async fn commit_reset_credit(
        self: &Arc<Self>,
        id: String,
        request: ResetCreditCommitRequest,
    ) -> Result<ResetCreditResult, Error> {
        // Retain ownership of the per-account lock and terminal persistence even
        // if the HTTP caller disappears after dispatch. Never resubmit the POST.
        let admitted = self.reset_credits.admit()?;
        let poller = self.clone();
        crate::boxes::spawn(async move {
            let _admitted = admitted;
            poller.commit_reset_credit_inner(id, request).await
        })
        .await
        .map_err(|_| Error::Unknown)?
    }

    async fn commit_reset_credit_inner(
        &self,
        id: String,
        request: ResetCreditCommitRequest,
    ) -> Result<ResetCreditResult, Error> {
        if !request.confirm {
            return Err(Error::Stale);
        }
        let entry = self.reset_credits.entry(&id)?;
        let mut entry = entry.try_lock().map_err(|_| Error::Busy)?;
        let _process_lock = self.reset_process_lock(&id).await?;
        // A confirmation is spent before any await, including stale/refused ones.
        let preview = entry.preview.take().ok_or(Error::Stale)?;
        let valid_until =
            DateTime::parse_from_rfc3339(&preview.wire.expires_at).map_err(|_| Error::Stale)?;
        if request.preview_token != preview.wire.preview_token
            || Utc::now() >= valid_until
            || request.preview_token.len() != 32
            || preview.wire.account != id
        {
            return Err(Error::Stale);
        }
        let (account, tokens) = self.reset_credentials(&id).await?;
        if !same_confirmation_account(&account, &preview.account) {
            return Err(Error::Stale);
        }
        let prior = self.reset_fence(&id, None).await?;
        if prior.as_ref().is_some_and(|f| {
            f.outcome == ResetCreditOutcome::Unknown
                || f.identity != account.identity.canonical_key()
        }) {
            return Err(Error::Unknown);
        }
        let inventory = self.reset_details(&account, &tokens).await?;
        let grant = claude::choose(&inventory, Some(&preview.wire.grant.id), Utc::now())
            .map_err(|_| Error::Stale)?;
        if prior
            .as_ref()
            .is_some_and(|f| f.spent_codex(&account, &grant.id))
            || grant != &preview.wire.grant
            || inventory.available_count != preview.wire.inventory.available_count
            || inventory.grants != preview.wire.inventory.grants
            || !claude::same_grant(&inventory, &preview.wire.inventory, &grant.id)
            || self.reset_windows(&account, &tokens).await? != preview.windows
            || Utc::now() >= valid_until
            || !same_confirmation_account(
                &self.load(&id).await.map_err(|_| Error::Unavailable)?,
                &account,
            )
            || self.store.writes_stopped()
        {
            return Err(Error::Stale);
        }
        let grant = grant.clone();
        self.redeem_verified(
            &mut entry,
            Verified {
                account,
                tokens,
                inventory,
                grant,
                valid_until: valid_until.with_timezone(&Utc),
                automatic: None,
            },
        )
        .await
    }

    // Manual and automatic use share exactly one provider request, durable
    // unknown-outcome fence and read-only reconciliation path.
    async fn redeem_verified(
        &self,
        entry: &mut reset::Entry,
        verified: Verified,
    ) -> Result<ResetCreditResult, Error> {
        let Verified {
            account,
            tokens,
            inventory,
            grant,
            valid_until,
            automatic,
        } = verified;
        let id = account.id.clone();
        let time = automatic.as_ref().map(|a| a.time).unwrap_or_default();
        let selected_clears = inventory
            .claude
            .as_ref()
            .and_then(|facts| facts.grants.iter().find(|g| g.id == grant.id))
            .map(|g| g.clears.clone())
            .unwrap_or_default();
        let mut spent = std::collections::BTreeMap::new();
        if account.provider == Provider::Codex
            && let Some(previous) = self.reset_fence(&id, None).await?
        {
            if previous.identity != account.identity.canonical_key()
                || previous.outcome == ResetCreditOutcome::Unknown
            {
                return Err(Error::Unknown);
            }
            if previous.spent_codex(&account, &grant.id) {
                return Err(Error::Stale);
            }
            spent = previous.spent;
            if matches!(
                previous.outcome,
                ResetCreditOutcome::Reset | ResetCreditOutcome::AlreadyRedeemed
            ) {
                // 이전 버전이 남긴 만료 미상 ID도 버리지 않는다.
                spent
                    .entry(format!("{:x}", Sha256::digest(previous.grant.as_bytes())))
                    .or_insert(DateTime::<Utc>::MAX_UTC);
            }
            spent.retain(|_, expiry| *expiry > time.now());
            if spent.len() >= 96 {
                return Err(Error::Unavailable);
            }
        }
        let mut fence = Fence {
            spent,
            version: 1,
            identity: account.identity.canonical_key(),
            grant: grant.id.clone(),
            request: format!("{:032x}", rand::random::<u128>()),
            outcome: ResetCreditOutcome::Unknown,
            claude: claude::witness(&inventory, &grant.id),
        };
        let request = if account.provider == Provider::Claude {
            let path = claude::redeem_path(&account)?;
            self.reset_request(&account, &tokens, reqwest::Method::POST, &path)?
                .json(&serde_json::json!({"program":"cedar_ember","grant_id":fence.grant,"request_id":fence.request}))
        } else {
            self.reset_request(
                &account,
                &tokens,
                reqwest::Method::POST,
                &format!("{DETAILS}/consume"),
            )?
            .json(&RedemptionRequest {
                redeem_request_id: &fence.request,
                credit_id: &fence.grant,
            })
        };
        self.reset_fence(&id, Some(fence.clone())).await?;
        let reset_origin = if account.provider == Provider::Claude {
            self.runtime.capture_poll_origin(&id).await
        } else {
            None
        };
        // If takeover stopped this store while the durable write ran, leave
        // Unknown and refuse to send. The process lock spans both boundaries.
        if self.store.writes_stopped() {
            return Err(Error::Unknown);
        }
        let current = self.load(&id).await.map_err(|_| Error::Unknown)?;
        if !same_confirmation_account(&current, &account)
            || !reset_account_allowed(&current)
            || time.now() >= valid_until
            || claude::choose(&inventory, Some(&grant.id), time.now()).ok() != Some(&grant)
        {
            fence.outcome = ResetCreditOutcome::NothingToReset;
            self.reset_fence(&id, Some(fence)).await?;
            return Err(Error::Stale);
        }
        let approval = self
            .authorize_reset_send(&account, automatic.as_ref(), valid_until)
            .await;
        let mut guard = match approval {
            Ok(lock) => Some(lock),
            Err(e) => {
                // The HTTP future has not been constructed. There was no send.
                fence.outcome = ResetCreditOutcome::NothingToReset;
                self.reset_fence(&id, Some(fence)).await?;
                return Err(e);
            }
        };
        // A slow journal write or runtime suspension must not extend approval.
        if self.store.writes_stopped() || time.now() >= valid_until {
            drop(guard);
            fence.outcome = ResetCreditOutcome::NothingToReset;
            self.reset_fence(&id, Some(fence)).await?;
            if let Some(ticket) = automatic.as_ref() {
                self.finish_automatic(&id, ticket, ResetCreditOutcome::NothingToReset)
                    .await?;
            }
            return Err(Error::Stale);
        }
        let mut future = std::pin::pin!(request.send());
        let response = std::future::poll_fn(|cx| {
            let result = future.as_mut().poll(cx);
            drop(guard.take());
            result
        })
        .await;
        let mut codex_reset_windows = 0;
        let (outcome, claude_result) = if account.provider == Provider::Claude {
            match response {
                Ok(response) => {
                    self.claude_reset_response(&account, &tokens, response)
                        .await
                }
                Err(_) => (ResetCreditOutcome::Unknown, None),
            }
        } else {
            let outcome = match response {
                Ok(response) => {
                    let success = response.status().is_success();
                    match reset_body(response).await {
                        Ok(value) => serde_json::from_value::<Redemption>(value)
                            .map(|reply| {
                                if success && reply.code == ResetCreditOutcome::Reset {
                                    codex_reset_windows = reply.windows_reset;
                                }
                                if reply.code == ResetCreditOutcome::Refused {
                                    ResetCreditOutcome::Unknown
                                } else {
                                    reply.code
                                }
                            })
                            .unwrap_or(ResetCreditOutcome::Unknown),
                        Err(_) => ResetCreditOutcome::Unknown,
                    }
                }
                Err(_) => ResetCreditOutcome::Unknown,
            };
            (outcome, None)
        };
        fence.outcome = outcome;
        if account.provider == Provider::Codex
            && matches!(
                outcome,
                ResetCreditOutcome::Reset | ResetCreditOutcome::AlreadyRedeemed
            )
        {
            let expiry = match &grant.expires_at {
                ResetCreditExpiry::At { at } => at
                    .parse::<DateTime<Utc>>()
                    .unwrap_or(DateTime::<Utc>::MAX_UTC),
                _ => DateTime::<Utc>::MAX_UTC,
            };
            fence
                .spent
                .insert(format!("{:x}", Sha256::digest(grant.id.as_bytes())), expiry);
        }
        // If terminal persistence fails the durable pre-send Unknown remains.
        if self.reset_fence(&id, Some(fence.clone())).await.is_err() {
            return Err(Error::Unknown);
        }
        if let Some(ticket) = automatic.as_ref() {
            self.finish_automatic(&id, ticket, outcome).await?;
        } else if matches!(
            outcome,
            ResetCreditOutcome::Reset | ResetCreditOutcome::AlreadyRedeemed
        ) || (outcome == ResetCreditOutcome::Refused
            && claude_result
                .as_ref()
                .is_some_and(|r| r.result == "already_used"))
        {
            self.finish_manual_plan(&account, &inventory, &grant).await;
        }
        let refreshed = if claude_result
            .as_ref()
            .is_some_and(|r| r.reason.as_deref() == Some("authentication_required"))
        {
            Err(Error::Unavailable)
        } else {
            self.reset_details(&account, &tokens).await
        };
        let mut refresh_failed = refreshed.is_err();
        let mut inventory = refreshed.unwrap_or(inventory);
        fence.guard_cached(&account, &mut inventory);
        if outcome == ResetCreditOutcome::Unknown || refresh_failed {
            inventory.state = ResetCreditState::Stale;
            inventory.refusal = Some(ResetCreditRefusal::Stale);
        }
        entry.inventory = Some(inventory.clone());
        if matches!(
            outcome,
            ResetCreditOutcome::Reset | ResetCreditOutcome::AlreadyRedeemed
        ) {
            let recovery = if outcome == ResetCreditOutcome::Reset {
                let cleared: BTreeSet<String> = claude_result
                    .as_ref()
                    .filter(|result| result.result == "reset")
                    .into_iter()
                    .flat_map(|result| &result.cleared)
                    .filter(|window| selected_clears.contains(window))
                    .filter_map(|window| claude_reset_quota_window(window))
                    .map(str::to_owned)
                    .collect();
                reset_origin
                    .filter(|_| !cleared.is_empty())
                    .map(|origin| ClaudeResetRecovery {
                        expected: current,
                        origin,
                        cleared,
                    })
            } else {
                None
            };
            refresh_failed |= self
                .reset_success_usage(&account, recovery, codex_reset_windows)
                .await
                .is_err();
        }
        Ok(ResetCreditResult {
            account: id,
            outcome,
            inventory,
            refresh_failed,
            claude: claude_result,
        })
    }

    async fn reset_success_usage(
        &self,
        account: &Account,
        recovery: Option<ClaudeResetRecovery>,
        codex_reset_windows: u64,
    ) -> Result<(), Error> {
        // A confirmed reset gets one fresh read independent of the ordinary
        // auto/manual 5-minute budget. This is a GET, never a POST retry.
        let (current, tokens) = self.reset_credentials(&account.id).await?;
        if current.identity != account.identity || current.source != account.source {
            return Err(Error::Unavailable);
        }
        // 승인 직후 이 계정으로 보낸 단 한 번의 GET에만 적용한다.
        let reset_windows = if same_confirmation_account(&current, account)
            && current.token_meta == account.token_meta
            && current.generation == account.generation
        {
            codex_reset_windows
        } else {
            0
        };
        let account = &current;
        let table = self.binding_table();
        let asof = table
            .as_ref()
            .map(|table| table.begin_usage_observation_for(&account.id));
        let wait = if let Some(recovery) = &recovery {
            Some(recovery.origin.clone())
        } else {
            self.runtime.capture_poll_origin(&account.id).await
        };
        let outside = self.runtime.capture_outside_poll_origin(&account.id);
        let started_at = Utc::now();
        let response = self
            .reset_request(
                account,
                &tokens,
                reqwest::Method::GET,
                claude::usage_path(account.provider),
            )?
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        self.claude_read_status(account, &tokens, &response).await?;
        let body = reset_body(response).await?;
        let bytes = serde_json::to_vec(&body).map_err(|_| Error::Unavailable)?;
        let snapshot = super::parse::snapshot(account.provider, &bytes, Utc::now())
            .ok_or(Error::Unavailable)?;
        let complete = super::parse::is_complete_snapshot(account.provider, &bytes);
        if account.provider == Provider::Claude {
            // The descriptive PollUsageReport lane is deliberately Codex-only.
            // Follow the incumbent Claude observer + native reducer path instead
            // of weakening that lane's provider/generation fences.
            let current = self
                .load(&account.id)
                .await
                .map_err(|_| Error::Unavailable)?;
            if !same_confirmation_account(&current, account)
                || current.token_meta != account.token_meta
            {
                return Err(Error::Unavailable);
            }
            if let (Some(table), Some(asof)) = (table, asof) {
                if complete {
                    table.replace_usage_windows_asof_token(&account.id, &snapshot, asof);
                } else {
                    table.note_usage_observation_asof_token(&account.id, &snapshot, asof);
                }
            }
            let reported = snapshot.clone();
            let (expected, cleared) = recovery.map_or_else(
                || (account.clone(), BTreeSet::new()),
                |recovery| (recovery.expected, recovery.cleared),
            );
            // The native Store/cache owner proves known-window completeness and
            // fences retirement of inherited rejection before publishing facts.
            self.runtime
                .apply_reset_quota_snapshot(crate::account_runtime::ResetQuotaObservation {
                    expected,
                    cleared,
                    snapshot,
                    reported,
                    wait_origin: wait,
                    outside_origin: outside,
                    started_at,
                    complete,
                })
                .await
                .map_err(|_| Error::Unavailable)?;
            return Ok(());
        }
        let (_, _, reconciled) = self
            .runtime
            .apply_polled_usage_report(
                crate::account_runtime::PollUsageReport {
                    week: super::WeekEvidence::Unavailable,
                    reset_windows,
                    account: account.clone(),
                    access_token: zeroize::Zeroizing::new(tokens.access_token.clone()),
                    started_at,
                    snapshot,
                    complete,
                },
                wait,
                outside,
                false,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        let snapshot = reconciled.ok_or(Error::Unavailable)?;
        if let (Some(table), Some(asof)) = (table, asof) {
            if complete {
                table.replace_usage_windows_asof_token(&account.id, &snapshot, asof);
            } else {
                table.note_usage_observation_asof_token(&account.id, &snapshot, asof);
            }
        }
        Ok(())
    }

    async fn reset_process_lock(&self, id: &str) -> Result<std::fs::File, Error> {
        let directory = self.store.home().join("state/reset-credits");
        let name = format!("{:x}.lock", Sha256::digest(id.as_bytes()));
        crate::boxes::spawn_blocking(move || {
            crate::platform::ensure_private_dir_all(&directory).map_err(|_| Error::Unavailable)?;
            let file = crate::platform::open_reset_credit_lock(&directory.join(name))
                .map_err(|_| Error::Unavailable)?;
            fs2::FileExt::try_lock_exclusive(&file).map_err(|_| Error::Busy)?;
            Ok(file)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    async fn reset_fence(&self, id: &str, update: Option<Fence>) -> Result<Option<Fence>, Error> {
        #[cfg(test)]
        if update
            .as_ref()
            .is_some_and(|value| value.outcome != ResetCreditOutcome::Unknown)
            && self
                .reset_credits
                .fail_terminal_write
                .swap(false, Ordering::AcqRel)
        {
            return Err(Error::Unavailable);
        }
        let home = self.store.home().to_path_buf();
        let id = id.to_owned();
        crate::boxes::spawn_blocking(move || {
            let directory = home.join("state/reset-credits");
            let file = directory.join(format!("{:x}.json", Sha256::digest(id.as_bytes())));
            if let Some(value) = update {
                crate::platform::ensure_private_dir_all(&directory)
                    .map_err(|_| Error::Unavailable)?;
                let bytes = serde_json::to_vec(&value).map_err(|_| Error::Unavailable)?;
                if bytes.len() > 16 * 1024 {
                    return Err(Error::Unavailable);
                }
                crate::platform::atomic_write_binding(&file, &bytes)
                    .map_err(|_| Error::Unavailable)?;
                Ok(Some(value))
            } else {
                match crate::platform::read_private_bytes(&file, 16 * 1024) {
                    Ok(bytes) if bytes.len() <= 16 * 1024 => {
                        let value: Fence =
                            serde_json::from_slice(&bytes).map_err(|_| Error::Unknown)?;
                        if value.version != 1
                            || value.spent.len() > 96
                            || value
                                .spent
                                .keys()
                                .any(|h| h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()))
                        {
                            return Err(Error::Unknown);
                        }
                        Ok(Some(value))
                    }
                    Ok(_) => Err(Error::Unknown),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(_) => Err(Error::Unknown),
                }
            }
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

fn redemption_client() -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .use_rustls_tls()
        .tcp_nodelay(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(16)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(600))
        .build()
        .map_err(|_| Error::Unavailable)
}

#[derive(Deserialize)]
struct Redemption {
    code: ResetCreditOutcome,
    #[serde(default)]
    windows_reset: u64,
}

fn same_confirmation_account(a: &Account, b: &Account) -> bool {
    // Generations also change on descriptive observations. Compare the actual
    // account/permission facts, not ordinary usage or last-observed metadata.
    a.id == b.id
        && a.provider == b.provider
        && a.identity == b.identity
        && a.source == b.source
        && a.label == b.label
        && a.email == b.email
        && a.plan == b.plan
        && a.user_state == b.user_state
        && a.drain == b.drain
        && a.health == b.health
        && a.auth_failures == b.auth_failures
        && a.auth_probe_pending == b.auth_probe_pending
}

fn reset_account_allowed(account: &Account) -> bool {
    (account.provider == Provider::Codex
        || (account.provider == Provider::Claude && account.plan.as_deref() != Some("free")))
        && matches!(account.user_state, UserState::Active | UserState::Paused)
        && matches!(account.health, Health::Ready | Health::Cooling { .. })
}

async fn reset_body(mut response: reqwest::Response) -> Result<Value, Error> {
    if !response.status().is_success() {
        return Err(Error::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BODY as u64)
    {
        return Err(Error::Unavailable);
    }
    let mut body = zeroize::Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
        if chunk.len() > MAX_BODY.saturating_sub(body.len()) {
            return Err(Error::Unavailable);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
}

#[cfg(any(test, feature = "testkit"))]
fn reset_endpoint_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "http"
        && url.host_str().is_some_and(|host| {
            host.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        })
}

#[cfg(not(any(test, feature = "testkit")))]
fn reset_endpoint_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("chatgpt.com")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
}

#[cfg(windows)]
#[path = "reset_credits/takeover_methods.rs"]
mod takeover_methods;
