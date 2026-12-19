//! Tray-only projection. No API key enters the subscription pool or the account action API.
use super::*;
use qb_core::paid::PaidKeyView;

#[derive(Debug, Clone)]
pub struct PaidRow {
    pub spent: String,
    pub limit: String,
    pub remaining_fraction: Option<f64>,
    pub detail: String,
    pub tooltip: String,
    pub enabled: bool,
}

fn usd(value: u64) -> String {
    if value != 0 && value < 10_000 {
        return "<$0.01".into();
    }
    let cents = value.div_ceil(10_000);
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn exact(value: u64) -> String {
    let v = format!("${}.{:06}", value / 1_000_000, value % 1_000_000);
    let trimmed = v.trim_end_matches('0');
    if trimmed.ends_with('.') || trimmed.len() + 1 == v.find('.').unwrap() + 3 {
        usd(value)
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn row(key: &PaidKeyView, keys: &[PaidKeyView], now: DateTime<Utc>) -> AccountRow {
    let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
    let t = |ko: &'static str, en_text: &'static str| if en { en_text } else { ko };
    let peers = keys
        .iter()
        .filter(|k| {
            k.id == key.id || (key.organization.is_some() && k.organization == key.organization)
        })
        .filter_map(|k| k.caps);
    let daily = peers.clone().map(|cap| cap.daily).min();
    let total = peers.filter_map(|cap| cap.total).min();
    let spent = usd(key.daily_spent);
    let limit = daily
        .map(exact)
        .unwrap_or_else(|| t("미설정", "Unset").to_owned());
    let remaining_fraction = daily
        .filter(|v| *v > 0)
        .map(|v| v.saturating_sub(key.daily_spent) as f64 / v as f64);
    let expired = key
        .caps
        .and_then(|cap| cap.expires_at)
        .is_some_and(|expiry| expiry <= now.timestamp());
    let cap_reached = daily.is_some_and(|v| key.daily_spent >= v)
        || total.is_some_and(|v| key.total_spent >= v)
        || key.caps.is_some_and(|c| {
            c.rolling_5h.is_some_and(|v| key.rolling_5h_spent >= v)
                || c.rolling_7d.is_some_and(|v| key.rolling_7d_spent >= v)
        });
    let (text, tone) = if key.in_flight {
        (t("사용 중", "In use"), Tone::Use)
    } else if key.quarantined {
        (t("사용 차단", "Blocked"), Tone::Bad)
    } else if !key.enabled {
        (t("꺼짐", "Off"), Tone::Off)
    } else if expired {
        (t("기간 만료", "Expired"), Tone::Warn)
    } else if daily.is_none() || key.organization.is_none() {
        (t("확인 필요", "Check key"), Tone::Warn)
    } else if cap_reached {
        (t("한도 도달", "At limit"), Tone::Limit)
    } else {
        (t("예비", "Standby"), Tone::Ok)
    };
    let detail = format!("{} {spent} / {limit}", t("오늘", "Today"));
    let label = clean(&key.label);
    let name = if keys.iter().filter(|peer| peer.label == key.label).count() > 1 {
        format!("{} · {}", label, key.id)
    } else {
        label
    };
    let kind = t("API 키", "API key");
    let tooltip = format!(
        "{} · {} · {text}\n{} {} / {limit}\n{} {} / {}\n{}\n{}",
        name,
        kind,
        t("오늘", "Today"),
        exact(key.daily_spent),
        t("조직 누적", "Organization total"),
        exact(key.total_spent),
        total
            .map(exact)
            .unwrap_or_else(|| t("한도 없음", "No total limit").into()),
        if key.in_flight {
            t(
                "요청이 끝날 때까지 예상 최대 비용을 포함합니다.",
                "Includes the reserved amount until the request finishes.",
            )
        } else if !key.enabled {
            t("유료 대체 사용이 꺼져 있습니다.", "Paid fallback is off.")
        } else {
            t(
                "구독 한도가 부족할 때만 사용합니다.",
                "Used only after subscription exhaustion.",
            )
        },
        t(
            "이 PC에서 추정한 조직 합계입니다. 실제 청구액과 다를 수 있습니다.",
            "Estimated organization spend on this PC. Actual charges may differ."
        )
    );
    let raw = Account {
        id: format!("paid-{}", key.id),
        provider: "claude".into(),
        user_state: "active".into(),
        label: Some(name.clone()),
        health: Health {
            kind: "ready".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut row = project_row(&raw, name.clone(), now);
    row.paid = Some(PaidRow {
        spent,
        limit,
        remaining_fraction,
        detail: detail.clone(),
        tooltip: tooltip.clone(),
        enabled: key.enabled,
    });
    row.plan = Some(kind.into());
    row.plan_tooltip = Some(tooltip.clone());
    row.name_tooltip = Some(tooltip.clone());
    row.chip = Some(Chip {
        text: text.into(),
        tone,
    });
    row.chip_tooltip = Some(tooltip.clone());
    row.forecast_lines.clear();
    row.forecast_tooltip.clear();
    row.forecast_warning = false;
    row.excluded_reason = None;
    row.usage = None;
    row.reset_credits = None;
    row.menu.show_refresh_usage = false;
    row.menu.show_refresh_token = false;
    row.menu.show_relogin = false;
    row.menu.show_release_hold = false;
    row.menu.credits_enable_confirmation = None;
    row.menu.identity_line = format!("Claude · {kind}");
    row.menu.sessions_line.clear();
    row.accessible_name = format!("{name}, {kind}, {text}, {detail}");
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use qb_core::paid::PaidCaps;
    fn fixture() -> PaidKeyView {
        PaidKeyView {
            id: "ck-123456".into(),
            label: "studio".into(),
            enabled: true,
            organization: Some("org".into()),
            quarantined: false,
            caps: Some(PaidCaps {
                daily: 20_000_000,
                total: None,
                per_request: None,
                per_session: None,
                rolling_5h: None,
                rolling_7d: None,
                expires_at: None,
            }),
            total_spent: 59_465,
            daily_spent: 59_465,
            rolling_5h_spent: 0,
            rolling_7d_spent: 0,
            in_flight: false,
        }
    }
    #[test]
    fn paid_rows_visible_even_without_subscriptions_and_never_count_as_oauth() {
        let key = fixture();
        let b = PaidKeyView {
            id: "ck-abcdef".into(),
            enabled: false,
            caps: Some(PaidCaps {
                daily: 10_000_000,
                ..key.caps.unwrap()
            }),
            ..key.clone()
        };
        let view = project_with_paid("{}", SystemTime::now(), &[key, b]).unwrap();
        assert!(!view.empty && view.raw.accounts.is_empty());
        assert_eq!(view.sections[0].rows.len(), 2);
        assert!(view.sections[0].empty_message.is_none());
        let a = &view.sections[0].rows[0];
        let b = &view.sections[0].rows[1];
        assert_ne!(a.name, b.name);
        assert_eq!(a.paid.as_ref().unwrap().limit, "$10.00");
        assert!(a.accessible_name.contains("$0.06"));
        assert!(!b.paid.as_ref().unwrap().enabled);
        assert!(!a.menu.show_refresh_token && !a.menu.show_relogin && a.reset_credits.is_none());
    }
}
