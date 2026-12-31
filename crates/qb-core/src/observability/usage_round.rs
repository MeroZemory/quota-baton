//! Codex 응답에 딸린 관측과 직접 조회를 계정 캐시의 같은 잠금 안에서 판정한다.
use super::*;
use serde_json::Value;

/// 단기 회차 전환만으로 주간 차단이나 유료 사용을 해제하지 않는다.
pub(super) fn covers_limit(old: &Value, window: &Value) -> bool {
    let name = window["name"].as_str();
    match old["signals"]["active_limit"].as_str() {
        Some("primary" | "five_hour") => matches!(name, Some("primary" | "5h")),
        Some("secondary" | "seven_day") => matches!(name, Some("secondary" | "7d")),
        Some(claim) => Some(claim) == name,
        None => {
            old["signals"]["serving_from_credits"] != true
                && !old["windows"].as_array().is_some_and(|windows| {
                    windows.iter().any(|w| {
                        w["name"] != window["name"]
                            && (w["status"] == "rejected"
                                || w["used_pct"].as_f64().is_some_and(|p| p >= 99.))
                    })
                })
        }
    }
}

impl Observability {
    pub(crate) fn observe_codex_poll_reported(
        &self,
        id: &str,
        value: Value,
        removed: &BTreeSet<String>,
        cause: Option<&crate::accounts::QuotaCooling>,
        reset_windows: u64,
    ) -> Option<(Value, Value)> {
        let mut next: Snapshot = serde_json::from_value(value).ok()?;
        if cause.is_some_and(|c| !removed.contains(&c.window) || next.observed_at <= c.started_at)
            || next.windows.iter().any(|w| removed.contains(&w.name))
        {
            return None;
        }
        for w in &mut next.windows {
            if w.observed_at.is_some() {
                w.observed_at = Some(next.observed_at);
            }
        }
        self.remember_reported(
            id,
            next,
            true,
            Some(QuotaMerge::CodexPoll {
                removed,
                cause,
                reset_windows,
            }),
        )
    }
}

#[derive(Debug, PartialEq)]
enum Decision {
    Accept,
    Confirm,
    SameDeadlineRecovery,
    Pending,
    Previous,
    Rounding,
}

fn decide(
    prior: &Window,
    w: &mut Window,
    at: DateTime<Utc>,
    direct: bool,
    confirmed_recovery: bool,
    pre_reset: Option<f64>,
) -> Decision {
    if prior.used_pct.is_none() {
        return Decision::Accept;
    }
    let change = prior
        .reset_at
        .zip(w.reset_at)
        .map(|(a, b)| (b - a).num_seconds());
    if change.is_some_and(|d| d < -300) {
        return Decision::Previous;
    }
    let measured = direct
        && w.used_pct.is_some()
        && w.observed_at == Some(at)
        && w.reset_at.is_some_and(|reset| reset > at);
    let recovery = prior
        .used_pct
        .zip(w.used_pct)
        .map(|(a, b)| a - b)
        .unwrap_or_default();
    if change.is_some_and(|d| d > 300) {
        // 새 거절이 알려 준 더 늦은 차단 기한을 기존 기한으로 줄이지 않는다.
        if w.used_pct
            .is_some_and(|p| p >= 100. || w.status.as_deref() == Some("rejected"))
        {
            return if measured {
                Decision::Confirm
            } else {
                Decision::Accept
            };
        }
        // 예고만으로는 기존 수치를 버리지 않는다. 아직 끝나지 않은 창의
        // 이동식 기한은 차감이 계속되는 동안 새 측정 구간을 만들지 않는다.
        if prior.reset_at.is_some_and(|reset| reset > at) && w.used_pct.is_some() && recovery <= 0.0
        {
            w.reset_at = prior.reset_at;
            return Decision::Accept;
        }
        return if measured {
            Decision::Confirm
        } else {
            Decision::Pending
        };
    }
    // 짧은 시각 차이도 새 한도 거절의 기한을 줄여서는 안 된다.
    // HTTP 429 본문과 헤더의 해제 시각은 재개를 위해 정확히 일치해야 한다.
    let extends_hold = prior.reset_at.zip(w.reset_at).is_some_and(|(a, b)| b > a)
        && (w.used_pct.is_some_and(|p| p >= 100.) || w.status.as_deref() == Some("rejected"));
    if change.is_some() && !extends_hold {
        w.reset_at = prior.reset_at;
    }
    if w.used_pct.is_none()
        && (prior.reset_at.is_some_and(|r| r <= at)
            || (prior.reset_at.is_none() && w.reset_at.is_some()))
    {
        return Decision::Pending;
    }
    if recovery > 0.0 {
        if confirmed_recovery
            && measured
            && change.is_some()
            && w.reset_at.is_some_and(|reset| reset > at)
        {
            return Decision::SameDeadlineRecovery;
        }
        return if recovery <= 1.0 {
            Decision::Rounding
        } else {
            Decision::Pending
        };
    }
    // 같은 기한의 이전 응답은 시각만으로 구별할 수 없다. 리셋 전
    // 수치로 한 번에 되돌아가면 직접 재확인하고, 명시적 거절·유료 신호는 보존한다.
    if !direct
        && recovery < -1.0
        && pre_reset
            .zip(w.used_pct)
            .is_some_and(|(old, used)| used >= old - 1.)
    {
        return Decision::Pending;
    }
    if measured
        && (prior.reset_at.is_none() || prior.reset_at == w.reset_at)
        && w.reset_at.is_some_and(|reset| reset > at)
    {
        return Decision::Confirm;
    }
    Decision::Accept
}

pub(super) fn reduce(old: &Value, next: &mut Snapshot, mode: Option<QuotaMerge<'_>>) -> Option<()> {
    let direct = match mode {
        Some(QuotaMerge::CodexPassive) => false,
        Some(QuotaMerge::CodexPoll { .. }) => true,
        _ => return Some(()),
    };
    let prior: Snapshot = serde_json::from_value(old.clone()).ok()?;
    let at = next.observed_at;
    if at < prior.observed_at
        || (direct
            && (at == prior.observed_at
                || prior
                    .windows
                    .iter()
                    .any(|w| w.observed_at.is_some_and(|t| t >= at))))
    {
        tracing::debug!(source = %next.source, observed_at = %at, reason = "late", "Codex usage");
        return None;
    }
    next.pending_resets = prior.pending_resets;
    next.pre_reset_usage = prior.pre_reset_usage;
    let mut redeemed = false;
    if let Some(QuotaMerge::CodexPoll {
        removed,
        reset_windows,
        ..
    }) = mode
    {
        next.pending_resets
            .retain(|name, _| !removed.contains(name));
        next.pre_reset_usage
            .retain(|name, _| !removed.contains(name));
        if reset_windows > 0 {
            // 응답에는 창 이름이 없다. 감소한 창이 확인된 개수보다 많으면 추정하지 않는다.
            let drops = next
                .windows
                .iter()
                .filter(|w| {
                    prior.windows.iter().any(|p| {
                        p.name == w.name && p.used_pct.zip(w.used_pct).is_some_and(|(a, b)| a > b)
                    })
                })
                .count() as u64;
            redeemed = drops <= reset_windows;
        }
    }
    let mut previous = false;
    let mut pending_changed = false;
    let mut skipped = false;
    next.windows.retain_mut(|w| {
        let Some(last) = prior.windows.iter().find(|old| old.name == w.name) else {
            return true;
        };
        let reset = w.reset_at;
        let pre_reset = next.pre_reset_usage.get(&w.name).copied();
        // R29의 명시적 거절 → 허용 전환은 단순한 수치 하락과 구별한다.
        // 실제 보호 해제는 기존 계정 상태 처리기가 원인과 전역 차단까지 확인한다.
        let allowed_again = (last.status.as_deref() == Some("rejected")
            || last.used_pct.is_some_and(|p| p >= 100.))
            && matches!(w.status.as_deref(), Some("allowed" | "allowed_warning"))
            && w.used_pct.is_some_and(|used| used <= 95.)
            && next.signals.limit_reached != Some(true)
            && next.signals.serving_from_credits != Some(true)
            && next.signals.active_limit.as_deref() != Some("credits");
        let decision = decide(last, w, at, direct, redeemed || allowed_again, pre_reset);
        tracing::debug!(source = %next.source, observed_at = %at, window = %w.name,
            prior_at = ?last.observed_at, prior_reset = ?last.reset_at,
            incoming_reset = ?reset, ?decision, "Codex usage");
        match decision {
            Decision::Accept => return true,
            Decision::Confirm | Decision::SameDeadlineRecovery => {
                if decision == Decision::SameDeadlineRecovery {
                    next.pre_reset_usage
                        .insert(w.name.clone(), last.used_pct.expect("measured drop"));
                } else if last.reset_at != w.reset_at
                    || pre_reset
                        .zip(w.used_pct)
                        .is_some_and(|(old, used)| used >= old - 1.)
                {
                    next.pre_reset_usage.remove(&w.name);
                }
                next.pending_resets.remove(&w.name);
                return true;
            }
            Decision::Previous => previous = true,
            Decision::Pending => {
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    next.pending_resets.entry(w.name.clone())
                {
                    entry.insert(at);
                    pending_changed = true;
                }
                if w.status.as_deref() == Some("rejected") {
                    w.used_pct = None;
                    w.observed_at = None;
                    w.reset_at = None;
                    return true;
                }
            }
            Decision::Rounding => {}
        }
        skipped = true;
        false
    });
    if previous {
        // 이미 지난 회차의 응답에서 온 계정 단위 신호도 재적용하지 않는다.
        if next.windows.is_empty() && !pending_changed {
            return None;
        }
        for w in &mut next.windows {
            w.status = None;
        }
        next.signals = Signals::default();
        next.plan = None;
        next.credits = None;
    } else if skipped || !next.pending_resets.is_empty() {
        // 회복을 입증하지 못해도 현재의 거절·유료 사용은 즉시 반영한다.
        let s = &mut next.signals;
        s.limit_reached = s.limit_reached.filter(|v| *v);
        s.serving_from_credits = s.serving_from_credits.filter(|v| *v);
        s.active_limit = s
            .active_limit
            .take()
            .filter(|v| v == "credits" || s.limit_reached == Some(true));
        if !direct
            && next.windows.is_empty()
            && !pending_changed
            && s.is_empty()
            && next.credits.is_none()
            && next.plan.is_none()
        {
            return None;
        }
    }
    Some(())
}
