//! 구독량 목표는 배정부터, 속도는 전송할 때 적용한다. 두 판단 모두 같은 회차를 사용한다.
use super::RelayState;
use crate::{
    accounts::{Account, Provider},
    config::{CodexPace, CodexPaceMode as Mode},
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex};

const FAST: &str = "priority";
const STANDARD: &str = "default";
const STALE_SECS: i64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Original {
    Standard,
    Fast,
    Other,
}

pub(super) fn original(bytes: &[u8]) -> Original {
    #[derive(serde::Deserialize)]
    struct Fields {
        #[serde(default, deserialize_with = "tier")]
        service_tier: Option<String>,
    }
    fn tier<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        <String as serde::Deserialize>::deserialize(d).map(Some)
    }
    match serde_json::from_slice::<Fields>(bytes) {
        Ok(v) => match v.service_tier.as_deref() {
            None | Some("default") => Original::Standard,
            Some("priority") => Original::Fast,
            _ => Original::Other,
        },
        Err(_) => Original::Other,
    }
}

#[derive(Clone)]
pub(crate) struct Controller(std::sync::Arc<Mutex<Inner>>, DateTime<Utc>);

impl Default for Controller {
    fn default() -> Self {
        Self(Default::default(), Utc::now())
    }
}

#[derive(Default)]
struct Inner {
    poller: std::sync::Weak<crate::quota::UsagePoller>,
    reserve_plan: Option<CodexPace>,
    epoch: u64,
    accounts: BTreeMap<String, Track>,
    // 정책을 껐다 켜도 같은 관측을 두 번 쓰지 않는다. 만료된 표본은 다음 변경 때 버린다.
    raised: BTreeMap<String, DateTime<Utc>>,
}
#[derive(Default)]
struct Track {
    status: &'static str,
    // 회차 변경, 조기 마감, 리셋권 사용을 감지하면 같은 허용을 연장하지 않는다.
    end: Option<i64>,
    grant: Option<String>,
    goal: (bool, i64),
    cycle: BTreeMap<String, (i64, f64)>,
    stopped: bool,
    last_raise: Option<DateTime<Utc>>,
    last_direction: Option<(&'static str, i64)>,
    unconfirmed: bool,
    fixed_excess: bool,
}

pub(super) struct Proposal {
    pub(super) tier: &'static str,
    epoch: u64,
    until: i64,
    observed: DateTime<Utc>,
    plan: CodexPace,
    group: Option<group::Proof>,
    revision: u64,
    room: f64,
    target: Target,
    cycle: BTreeMap<String, (i64, f64)>,
    timestamps: BTreeMap<String, DateTime<Utc>>,
}

impl Controller {
    // 관측 저장소는 릴레이보다 먼저 만들어진다. 가속의 시작 기준은 릴레이가 준비된 시각이다.
    pub(super) fn for_relay(&self, poller: &std::sync::Arc<crate::quota::UsagePoller>) -> Self {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).poller = std::sync::Arc::downgrade(poller);
        Self(self.0.clone(), Utc::now())
    }

    #[cfg(test)]
    pub(super) fn reset(&self, targets: BTreeMap<String, Option<Target>>) {
        self.apply(targets, &CodexPace::default());
    }

    pub(super) fn apply(&self, targets: BTreeMap<String, Option<Target>>, plan: &CodexPace) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.epoch = g.epoch.wrapping_add(1);
        g.reserve_plan = (plan.use_reserve || plan.after_goal).then(|| plan.clone());
        let now = Utc::now();
        for (id, track) in std::mem::take(&mut g.accounts) {
            if let Some(at) = track.last_raise {
                g.raised.insert(id, at);
            }
        }
        g.raised
            .retain(|_, at| (now - *at).num_seconds() < STALE_SECS);
        for (id, target) in targets {
            let mut t = Track {
                last_raise: g.raised.get(&id).copied(),
                status: "waiting",
                ..Track::default()
            };
            if let Some(target) = target {
                t.end = Some(target.end);
                t.grant = target.grant;
                t.goal = target.goal;
            } else {
                t.stopped = true;
                t.status = "stopped";
            }
            g.accounts.insert(id, t);
        }
    }

    pub(super) fn check_targets(&self, targets: BTreeMap<String, Option<Target>>, now: i64) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for (id, target) in targets {
            let Some(track) = g.accounts.get_mut(&id) else {
                continue;
            };
            if track.end.is_some_and(|end| end <= now)
                || target.as_ref().is_some_and(|t| {
                    Some(t.end) != track.end || t.grant != track.grant || t.goal != track.goal
                })
            {
                track.stopped = true;
            } else if target.is_none() {
                track.status = "waiting";
            }
        }
    }

    pub(super) fn status(&self, plan: &CodexPace) -> BTreeMap<String, String> {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.accounts
            .iter()
            .filter(|(id, _)| plan.accounts.contains(id))
            .map(|(id, t)| {
                (
                    id.clone(),
                    if t.stopped && t.end.is_none() {
                        "target_unknown"
                    } else if t.stopped || t.end.is_some_and(|end| end <= Utc::now().timestamp()) {
                        "stopped"
                    } else if t.fixed_excess
                        && matches!(t.status, "limited" | "standard" | "no_slow")
                    {
                        "fixed_excess"
                    } else {
                        t.status
                    }
                    .to_owned(),
                )
            })
            .collect()
    }

    // 설정 화면을 열지 않거나 요청 속도를 고정해도 새 회차의 허용은 상속하지 않는다.
    // 캐시의 쓰기 잠금 아래서 호출되므로 여기서는 다른 잠금을 얻지 않는다.
    pub(crate) fn observe_reserve_cycle(&self, id: &str, q: &Value, now: DateTime<Utc>) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.reserve_plan.is_none() {
            return;
        }
        if let Some(t) = g.accounts.get_mut(id)
            && !t.stopped
            && let Some(end) = t.end
            && let Ok(s) = sample(q, now, end, [0, 0])
        {
            t.observe(&s, end, now.timestamp());
        }
    }

    #[cfg(test)]
    fn reserve_active(&self, id: &str, plan: &CodexPace, q: &Value, now: DateTime<Utc>) -> bool {
        self.reserve_until(id, plan, q, now, Default::default())
            .is_some()
    }

    pub(crate) fn reserve_until(
        &self,
        id: &str,
        plan: &CodexPace,
        q: &Value,
        now: DateTime<Utc>,
        policy: crate::config::QuotaPolicy,
    ) -> Option<i64> {
        if !plan.use_reserve
            || plan.mode == Mode::Off
            || plan.until <= now.timestamp()
            || !plan.accounts.iter().any(|key| key == id)
            || q["pending_resets"]
                .as_object()
                .is_some_and(|m| !m.is_empty())
            || q["signals"]["limit_reached"] == true
            || q["signals"]["serving_from_credits"] == true
            || q["signals"]["active_limit"] == "credits"
        {
            return None;
        }
        let mut s = sample(q, now, plan.until, [0, 0]).ok()?;
        s.check_goal(plan, now, q).ok()?;
        // 재고 잠금과 관측 잠금을 동시에 보유하지 않는다. 단일 조회에서 확인한
        // 리셋권과 마감만 인정한다. 일시적인 조회 실패는 기존 예약으로 복귀한다.
        let grant = if plan.mode == Mode::Balance && policy.boost_expiry {
            let poller = self.0.lock().ok()?.poller.upgrade()?;
            let inventory = poller.reset_credit_cached(id, Provider::Codex);
            let credit = crate::reset_credits::model::choose(&inventory, now).ok()?;
            let qb_proto::reset_credits::ResetCreditExpiry::At { at } = &credit.expires_at else {
                return None;
            };
            let end = at
                .parse::<DateTime<Utc>>()
                .ok()?
                .timestamp()
                .checked_sub(300)?;
            Some((credit.id.clone(), end))
        } else {
            None
        };
        let mut g = self.0.lock().ok()?;
        if g.reserve_plan.as_ref() != Some(plan) {
            return None;
        }
        let t = g.accounts.get_mut(id)?;
        let end = t.end?;
        if plan.mode == Mode::Balance
            && (t.goal != (policy.boost_expiry, policy.boost_until)
                || grant.as_ref().is_some_and(|(key, at)| match &t.grant {
                    Some(original) => original != key || *at != end,
                    None => *at <= end,
                }))
        {
            t.stopped = true;
        }
        // 변경 전 복사한 스냅샷과 적용 직후 아직 확인하지 못한 회차는 허용하지 않는다.
        (!t.stopped
            && now.timestamp() < end
            && t.cycle.len() == s.cycle.len()
            && s.cycle.iter().all(|(key, (reset, used))| {
                t.cycle
                    .get(key)
                    .is_some_and(|(r, u)| r.abs_diff(*reset) <= 60 && used == u)
            })
            && s.room > 0.
            && (s.room > 1. || safe_credits(&q["credits"])))
        .then_some(end.min(s.valid_until))
    }

    pub(super) fn feedback(&self, id: &str, epoch: u64, reported: &str) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if epoch == g.epoch
            && let Some(t) = g.accounts.get_mut(id)
            && reported != FAST
        {
            t.unconfirmed = true;
            t.status = "unconfirmed";
        }
    }
}

fn supported(model: Option<&str>) -> bool {
    matches!(
        model,
        Some(
            "gpt-6.3-astra"
                | "gpt-6.2-astra"
                | "gpt-6.2-sol"
                | "gpt-6.1-sol"
                | "gpt-6.1-terra"
                | "gpt-6-astra"
                | "gpt-6-sol"
                | "gpt-6-luna"
        )
    )
}

fn safe_credits(credits: &Value) -> bool {
    credits["has_credits"].as_bool() == Some(false)
        && credits["unlimited"].as_bool() == Some(false)
        && credits["balance"].as_f64() == Some(0.0)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    goal: (bool, i64),
    end: i64,
    grant: Option<String>,
}

struct Sample {
    timestamps: BTreeMap<String, DateTime<Utc>>,
    valid_until: i64,
    observed: DateTime<Utc>,
    end: i64,
    room: f64,
    cycle: BTreeMap<String, (i64, f64)>,
}

impl Sample {
    // 목표를 지난 뒤에는 그 이후에 같은 회차를 관측한 경우만 인정한다.
    // 목표 전의 전송 허가와 예약분 허용도 그 경계를 넘지 않는다.
    fn check_goal(
        &mut self,
        plan: &CodexPace,
        now: DateTime<Utc>,
        q: &Value,
    ) -> Result<(), &'static str> {
        if plan.after_goal {
            let goal = plan.goal_at();
            if now.timestamp() < goal {
                self.valid_until = self.valid_until.min(goal);
            } else if self.observed.timestamp() < goal
                || q["pending_resets"]
                    .as_object()
                    .is_some_and(|m| !m.is_empty())
            {
                return Err("waiting");
            }
        }
        Ok(())
    }
}

fn sample(
    q: &Value,
    now: DateTime<Utc>,
    end: i64,
    floors: [u8; 2],
) -> Result<Sample, &'static str> {
    read_sample(q, now, end, floors, true)
}

fn read_sample(
    q: &Value,
    now: DateTime<Utc>,
    end: i64,
    floors: [u8; 2],
    fresh: bool,
) -> Result<Sample, &'static str> {
    let mut sample = Sample {
        observed: now,
        end,
        valid_until: end,
        timestamps: BTreeMap::new(),
        room: 100.,
        cycle: BTreeMap::new(),
    };
    let mut found = [false; 2];
    for row in q["windows"].as_array().ok_or("unknown")? {
        let weekly = crate::bindings::account_window(Provider::Codex, row).ok_or("unknown")?;
        let slot = usize::from(weekly);
        if found[slot] {
            return Err("unknown");
        }
        found[slot] = true;
        let used = row["used_pct"]
            .as_f64()
            .filter(|n| (0.0..=100.0).contains(n))
            .ok_or("unknown")?;
        let at = row["observed_at"]
            .as_str()
            .and_then(|v| v.parse::<DateTime<Utc>>().ok())
            .ok_or("unknown")?;
        let reset = row["reset_at"]
            .as_str()
            .and_then(|v| v.parse::<DateTime<Utc>>().ok())
            .ok_or("unknown")?;
        if at > now || (fresh && (now - at).num_seconds() >= STALE_SECS) || reset <= now {
            return Err("stale");
        }
        sample
            .timestamps
            .insert(row["name"].as_str().ok_or("unknown")?.into(), at);
        sample.cycle.insert(
            row["name"].as_str().ok_or("unknown")?.into(),
            (reset.timestamp(), used),
        );
        sample.observed = sample.observed.min(at);
        // 5시간 한도가 먼저 회복돼도 주간 목표를 그 시각으로 앞당겨서는 안 된다.
        sample.valid_until = sample.valid_until.min(reset.timestamp());
        if weekly {
            sample.end = sample.end.min(reset.timestamp());
        }
        sample.room = sample.room.min(100. - used - f64::from(floors[slot]));
    }
    if sample.cycle.is_empty() || (0..2).any(|i| !found[i] && floors[i] > 0) {
        return Err("unknown");
    }
    if !found[1] {
        sample.end = sample.valid_until;
    }
    Ok(sample)
}

impl Track {
    fn observe(&mut self, s: &Sample, deadline: i64, now: i64) -> bool {
        let end = *self.end.get_or_insert(deadline);
        if end <= now
            || deadline != end
            || (!self.cycle.is_empty()
                && (self.cycle.len() != s.cycle.len()
                    || self.cycle.iter().any(|(k, (reset, used))| {
                        s.cycle
                            .get(k)
                            .is_none_or(|(r, u)| r.abs_diff(*reset) > 60 || *u < *used)
                    })))
        {
            self.stopped = true;
        }
        for (k, v) in &s.cycle {
            self.cycle.entry(k.clone()).or_insert(*v).1 = v.1;
        }
        !self.stopped
    }

    fn advise(
        &self,
        mode: Mode,
        slow_fast: bool,
        s: &Sample,
        now: i64,
        bounds: Option<(i64, i64)>,
        can_raise: bool,
    ) -> Result<&'static str, &'static str> {
        if self.stopped {
            return Err("stopped");
        }
        if now >= s.valid_until || mode == Mode::Off {
            return Err("limited");
        }
        if mode == Mode::Balance {
            let (soon, late) = bounds.ok_or("unknown")?;
            let left = s.end - now;
            // 한도 오차는 기존 배정의 소진시간 범위에 포함된다. 경계에서는 원래 속도를 쓴다.
            let tolerance = (left / 20).clamp(30, 300);
            if late.saturating_add(tolerance) < left {
                return if slow_fast {
                    Ok(STANDARD)
                } else {
                    Err("no_slow")
                };
            }
            if soon < left {
                return Err("balanced");
            }
            if self.unconfirmed {
                return Err("unconfirmed");
            }
            if self
                .last_raise
                .is_some_and(|previous| s.observed <= previous)
            {
                return Err("waiting");
            }
            if self
                .last_direction
                .is_some_and(|(dir, at)| dir == STANDARD && now - at < 60)
            {
                return Err("waiting");
            }
        }
        if !can_raise || s.room <= 1. {
            return Err("protected");
        }
        Ok(FAST)
    }
}

mod group;

impl RelayState {
    // 적용 후 첫 요청 전에도 회차가 바뀔 수 있다. 이미 확인된 창만 비교하며,
    // 마감 확인·설정 조회만으로 가속 권한이나 추가 사용량 표본을 만들지 않는다.
    // poll_ready 이후와 HTTP 본문 준비가 끝난 직후에 호출한다. 새 관측과 현재
    // 계획으로만 검사한다. 이 시점에는 디스크 읽기와 비동기 대기가 허용되지 않는다.
    pub(crate) fn reserve_dispatch_allowed(&self, id: &str, model: Option<&str>) -> bool {
        let Some(mut account) = self.store.reserve_recheck_account(id) else {
            return true;
        };
        // 모델 권한 거절은 계정 냉각과 별도로 카탈로그에도 기록된다.
        if self.accounts.blocked_in_memory(id)
            || model.is_some_and(|model| {
                !self
                    .catalogs
                    .entitled_accounts(std::slice::from_ref(&account.id), model, true)
                    .is_ok_and(|entitled| entitled.contains(id))
            })
        {
            return false;
        }
        // 예약이 없는 창에서도 대기 중 실제 한도나 유료 사용 보호선에 닿을 수 있다.
        let quota = self
            .accounts
            .selection_quota(&account, self.observability.quota_snapshot(id));
        crate::account_runtime::quota_policy::project(
            &self.store,
            &self.observability,
            &mut account,
            quota.as_ref(),
            Utc::now(),
        );
        self.bindings.account_dispatch_eligible(
            &crate::bindings::Candidate {
                quota,
                account,
                inflight: 0,
            },
            model,
        )
    }

    pub(super) fn check_pace_cycles(&self, plan: &CodexPace, now: DateTime<Utc>) {
        for id in &plan.accounts {
            // 오래된 수치로 허용하지는 않지만, 그 수치가 속한 회차는 적용 시점에 고정한다.
            let seed = self
                .observability
                .quota_snapshot(id)
                .and_then(|q| read_sample(&q, now, plan.until, [0, 0], !plan.use_reserve).ok());
            let mut state = self.pace.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(track) = state.accounts.get_mut(id)
                && !track.stopped
                && let Some(deadline) = track.end
            {
                if let Some(s) = seed {
                    track.observe(&s, deadline, now.timestamp());
                } else if (plan.use_reserve || plan.after_goal) && track.cycle.is_empty() {
                    track.stopped = true;
                }
            }
        }
    }

    // 기간이 끝났거나 회차가 바뀌어 중단된 계정만 수동 고정으로 복귀한다.
    // 자료 부족·보호 보류 때에는 전역 조절을 우회해서 가속하지 않는다.
    pub(super) fn manual_speed(&self, id: &str, now: i64) -> Option<&'static str> {
        let (manual, plan) = self.store.codex_tier_and_pace(id, now);
        if manual.is_some() || !plan.accounts.iter().any(|key| key == id) {
            return manual;
        }
        let stopped = self
            .pace
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .accounts
            .get(id)
            .is_some_and(|t| t.end.is_some_and(|end| t.stopped || end <= now));
        if stopped {
            self.store.fixed_tier(id, now)
        } else {
            None
        }
    }

    // 계정 우선이면 대기 중 새로 생긴 고정도 적용될 수 있다.
    pub(super) fn speed_can_switch(&self, id: &str, now: i64) -> bool {
        let plan = self.store.codex_pace();
        plan.accounts.iter().any(|key| key == id)
            && (plan.account_first || self.store.fixed_tier(id, now).is_some())
    }

    pub(super) fn pace_deadlines(
        &self,
        ids: impl Iterator<Item = String>,
        now: DateTime<Utc>,
    ) -> BTreeMap<String, i64> {
        let preview = CodexPace {
            mode: Mode::Balance,
            until: i64::MAX,
            ..Default::default()
        };
        ids.filter(|id| id.starts_with("cx-"))
            .filter_map(|id| {
                let end = self
                    .pace_target(&id, &preview, now)
                    .map_or(0, |target| target.end);
                (end != i64::MAX).then_some((id, end))
            })
            .collect()
    }
    pub(super) fn pace_target(
        &self,
        id: &str,
        plan: &CodexPace,
        now: DateTime<Utc>,
    ) -> Option<Target> {
        let mut target = Target {
            goal: (false, 0),
            end: plan.until,
            grant: None,
        };
        if plan.mode == Mode::Balance {
            let common = self.bindings.spread_threshold_snapshot().codex_reset_at;
            // 목표와 같은 공통 예정일은 종료 조건이 아니다. 더 이른 별도 마감은 유지한다.
            if common > now.timestamp() && common < plan.goal_at() {
                target.end = target.end.min(common);
            }
            let policy = self.store.quota_policy(id);
            target.goal = (policy.boost_expiry, policy.boost_until);
            if policy.boost_expiry {
                let inv = self.quota.reset_credit_cached(id, Provider::Codex);
                let grant = crate::reset_credits::model::choose(&inv, now).ok()?;
                let qb_proto::reset_credits::ResetCreditExpiry::At { at } = &grant.expires_at
                else {
                    return None;
                };
                let end = at
                    .parse::<DateTime<Utc>>()
                    .ok()?
                    .timestamp()
                    .checked_sub(300)?;
                if end <= target.end {
                    target.end = end;
                    target.grant = Some(grant.id.clone());
                }
            } else if policy.boost_until > now.timestamp() {
                target.end = target.end.min(policy.boost_until);
            }
        }
        (now.timestamp() < target.end).then_some(target)
    }

    pub(super) async fn pace_proposal(&self, id: &str, model: Option<&str>) -> Option<Proposal> {
        let (manual, plan) = self.store.codex_tier_and_pace(id, Utc::now().timestamp());
        if manual.is_some() {
            return None;
        }
        if plan.mode == Mode::Off || !plan.accounts.iter().any(|a| a == id) {
            return None;
        }
        let store = self.store.clone();
        let key = id.to_owned();
        crate::boxes::spawn_blocking(move || store.load(&key))
            .await
            .ok()?
            .ok()?;
        self.prepared_pace(id, model)
    }

    // WebSocket은 최종 전송 허가 뒤 추가 대기나 디스크 읽기를 해서는 안 된다.
    pub(super) fn prepared_pace(&self, id: &str, model: Option<&str>) -> Option<Proposal> {
        let (manual, plan) = self.store.codex_tier_and_pace(id, Utc::now().timestamp());
        if manual.is_some() || plan.mode == Mode::Off || !plan.accounts.iter().any(|a| a == id) {
            return None;
        }
        let revision = self.store.pace_revision()?;
        let epoch = self.pace.0.lock().unwrap_or_else(|e| e.into_inner()).epoch;
        let result = if supported(model) {
            self.store.pace_account(id, revision).ok_or("waiting")
        } else {
            Err("unsupported")
        };
        let now = Utc::now();
        let inputs = result.and_then(|a| self.pace_input(&a, &plan, now));
        let group = inputs
            .as_ref()
            .ok()
            .and_then(|(sample, _, _, _)| self.group_balance(id, &plan, revision, now, sample.end));
        let mut g = self.pace.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.epoch != epoch {
            return None;
        }
        let t = g.accounts.entry(id.to_owned()).or_default();
        if t.stopped || t.end.is_some_and(|end| now.timestamp() >= end) {
            t.stopped = true;
            return None;
        }
        t.fixed_excess = false;
        let (mut sample, target, bounds, can_raise) = match inputs {
            Ok(x) => x,
            Err(reason) => {
                t.status = reason;
                return None;
            }
        };
        if t.grant != target.grant {
            t.stopped = true;
        }
        t.observe(&sample, target.end, now.timestamp());
        let bounds = match &group {
            Some(Ok(proof)) => {
                t.fixed_excess = proof.exhausted();
                proof.adjust(bounds)
            }
            Some(Err(reason)) => {
                t.status = reason;
                return None;
            }
            None => bounds,
        };
        // 만료·회차 검사는 실제 종료 시각으로 유지하고 속도 계산에만 소진 목표를 쓴다.
        sample.end = sample.end.min(plan.goal_at());
        match t.advise(
            plan.mode,
            plan.slow_fast,
            &sample,
            now.timestamp(),
            bounds,
            can_raise,
        ) {
            Ok(tier) => Some(Proposal {
                tier,
                group: group.and_then(Result::ok),
                epoch,
                until: sample.valid_until,
                target,
                cycle: sample.cycle,
                timestamps: sample.timestamps,
                revision,
                room: sample.room,
                observed: sample.observed,
                plan,
            }),
            Err(reason) => {
                t.status = reason;
                None
            }
        }
    }

    fn zero_credit_confirmed(&self, id: &str, now: DateTime<Utc>) -> bool {
        self.observability
            .dashboard()
            .try_placement_usage_forecast(id, now, None)
            .and_then(|f| f.credit)
            .is_some_and(|credit| {
                credit.balance == 0.0
                    && credit.observed_at <= now
                    && (now - credit.observed_at).num_seconds() < STALE_SECS
            })
    }

    fn pace_input(
        &self,
        a: &Account,
        plan: &CodexPace,
        now: DateTime<Utc>,
    ) -> Result<PaceInput, &'static str> {
        if a.provider != Provider::Codex || !a.eligible_at(None, now) || a.quota_cooling.is_some() {
            return Err("protected");
        }
        let q = self.observability.quota_snapshot(&a.id).ok_or("unknown")?;
        let target = self.pace_target(&a.id, plan, now).ok_or("waiting")?;
        let mut effective = a.clone();
        crate::account_runtime::quota_policy::include_reserve(
            &self.store,
            &self.observability,
            &mut effective,
            Some(&q),
            now,
        );
        let a = &effective;
        let mut bounds = None;
        if plan.mode == Mode::Balance {
            let stamp = q["observed_at"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .ok_or("unknown")?;
            let changed = self
                .bindings
                .try_count_change(&a.id)
                .and_then(|c| c.for_observation(stamp, false))
                .map_err(|_| "waiting")?;
            bounds = self.quota.boost_runout(a, Some(&q), now, changed);
        }
        let mut sample = sample(&q, now, target.end, [a.reserve_5h, a.reserve_7d])?;
        sample.check_goal(plan, now, &q)?;
        // 유료 폴백은 별도 권한이다. 새 대화를 끈 사용자의 기존 대화는 자동 가속하지 않는다.
        // 동시에 처리 중인 요청에도 여유를 남긴다. 이 값은 공급자의 확정 청구 상한이 아니다.
        // 재시작 전에 저장된 표본으로는 직전 가속 여부를 확인할 수 없다.
        if sample.observed < self.pace.1 {
            return Err("waiting");
        }
        let in_flight = self.accounts.inflight_count(&a.id);
        let can_raise = !a.allow_credits
            && safe_credits(&q["credits"])
            && self.zero_credit_confirmed(&a.id, now)
            && !a.drain
            && sample.room > 1.0 + (in_flight as f64 * 0.25);
        Ok((sample, target, bounds, can_raise))
    }

    // 시한이나 설정이 바뀌었으면 자동 변경을 버린다. 수동 고정은 호출자가 별도로 확인한다.
    pub(super) fn commit_pace(
        &self,
        id: &str,
        proposal: &Proposal,
        original: Original,
    ) -> Option<&'static str> {
        let now = Utc::now();
        if self.store.codex_tier_and_pace(id, now.timestamp()).1 != proposal.plan
            || self.store.pace_revision() != Some(proposal.revision)
            || self.pace_target(id, &proposal.plan, now).as_ref() != Some(&proposal.target)
            || now.timestamp() >= proposal.until
            || now < proposal.observed
            || (now - proposal.observed).num_seconds() >= STALE_SECS
        {
            return None;
        }
        if let Some(proof) = &proposal.group
            && !proof.current(self, id, proposal, now)
        {
            return None;
        }
        let latest = self.observability.quota_snapshot(id)?;
        if proposal.plan.after_goal
            && latest["pending_resets"]
                .as_object()
                .is_some_and(|m| !m.is_empty())
        {
            return None;
        }
        let rows = latest["windows"].as_array()?;
        if proposal.tier == FAST
            && (!safe_credits(&latest["credits"])
                || !self.zero_credit_confirmed(id, now)
                || proposal.room <= 1. + self.accounts.inflight_count(id) as f64 * 0.25)
        {
            return None;
        }
        let mut g = self.pace.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.epoch != proposal.epoch {
            return None;
        }
        let t = g.accounts.get_mut(id)?;
        if t.stopped {
            return None;
        }
        if rows.len() != proposal.cycle.len()
            || proposal
                .cycle
                .iter()
                .any(|(key, (_, used))| t.cycle.get(key).is_none_or(|(_, v)| v != used))
            || rows.iter().any(|w| {
                let Some((reset, used)) =
                    w["name"].as_str().and_then(|name| proposal.cycle.get(name))
                else {
                    return true;
                };
                let Some(time) = w["name"]
                    .as_str()
                    .and_then(|name| proposal.timestamps.get(name))
                else {
                    return true;
                };
                w["observed_at"]
                    .as_str()
                    .and_then(|v| v.parse::<DateTime<Utc>>().ok())
                    != Some(*time)
                    || w["used_pct"].as_f64() != Some(*used)
                    || w["reset_at"]
                        .as_str()
                        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                        .is_none_or(|r| r.timestamp() != *reset)
            })
        {
            return None;
        }
        match (original, proposal.tier) {
            (Original::Other, _) => {
                t.status = "unsupported";
                return None;
            }
            (Original::Standard, STANDARD) => {
                t.status = "limited";
                return None;
            }
            (Original::Fast, FAST) => {
                t.status = "keep_fast";
                return None;
            }
            _ => {}
        }
        if proposal.tier == FAST && proposal.plan.mode == Mode::Balance {
            if t.unconfirmed {
                t.status = "unconfirmed";
                return None;
            }
            if t.last_raise.is_some_and(|last| last >= proposal.observed) {
                return None;
            }
            t.last_raise = Some(now);
        }
        t.last_direction = Some((proposal.tier, now.timestamp()));
        t.status = if proposal.tier == FAST {
            "fast"
        } else {
            "standard"
        };
        Some(proposal.tier)
    }
}

type PaceInput = (Sample, Target, Option<(i64, i64)>, bool);

impl Proposal {
    pub(super) fn feedback_epoch(&self) -> Option<u64> {
        (self.tier == FAST && self.plan.mode == Mode::Balance).then_some(self.epoch)
    }
}

#[cfg(test)]
mod tests;
