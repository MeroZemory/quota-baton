//! 코어의 마지막 하한 판정을 표시한다. 반올림된 게이지에서 배정 권한을 추론하지 않는다.
use super::*;
use qb_proto::{AdminReserveStatus, AdminReserveWindow};

fn windows(s: &AdminReserveStatus) -> impl Iterator<Item = &AdminReserveWindow> {
    s.short.iter().chain(&s.weekly)
}
pub fn relevant(a: &Account) -> bool {
    a.reserve_status
        .as_ref()
        .is_some_and(|s| windows(s).any(|w| w.cause.is_some()))
}
pub(crate) fn app(a: &Account) -> Option<Value> {
    let s = a.reserve_status.as_ref()?;
    Some(serde_json::json!({
        "short":s.short,"weekly":s.weekly,"inflight":s.inflight,
        "new_allowed":windows(s).all(|w| w.new_allowed),
        "assigned_allowed":windows(s).all(|w| w.assigned_allowed)
    }))
}
fn labels<'a>(
    a: &Account,
    s: &'a AdminReserveStatus,
    en: bool,
) -> impl Iterator<Item = (String, &'a AdminReserveWindow)> {
    [
        (if en { "5h" } else { "5시간" }, a.reserve_5h, &s.short),
        (if en { "Weekly" } else { "주간" }, a.reserve_7d, &s.weekly),
    ]
    .into_iter()
    .filter_map(move |(name, n, w)| {
        let w = w.as_ref()?;
        let n = a.effective_floor(n);
        if n == 0 && a.pace_uses_reserve() {
            return None;
        }
        let mode = match (w.flexible && n < 100, en) {
            (true, true) => "flexible",
            (true, false) => "유연",
            (false, true) => "fixed",
            (false, false) => "고정",
        };
        Some((format!("{name} {n}% {mode}"), w))
    })
}
fn pending(w: &AdminReserveWindow) -> bool {
    !matches!(w.cause.as_deref(), None | Some("crossed" | "full"))
}
fn applies(a: &Account) -> bool {
    matches!(
        display_state(a),
        DisplayState::Ready | DisplayState::Drain | DisplayState::InUse
    ) && a.health.kind == "ready"
        && !a.probe_pending
        && !credit_protected(a)
}
fn outcome(a: &Account, s: &AdminReserveStatus, en: bool) -> &'static str {
    if windows(s).any(|w| !w.assigned_allowed) {
        if windows(s).any(|w| !w.assigned_allowed && !pending(w)) {
            if en {
                "Next requests blocked"
            } else {
                "다음 요청 차단"
            }
        } else if en {
            "On hold · Check usage"
        } else {
            "사용량 확인 전 보류"
        }
    } else if !applies(a) || a.pool_eligible != Some(true) {
        if en {
            "Reserve allows requests"
        } else {
            "남겨 둘 양 기준 통과"
        }
    } else if a.drain || windows(s).any(|w| !w.new_allowed) {
        if en {
            "Existing chats only"
        } else {
            "기존 대화만 허용"
        }
    } else if en {
        "New chats allowed"
    } else {
        "새 대화도 허용"
    }
}
pub(crate) fn summary(a: &Account, en: bool) -> Option<String> {
    let s = a.reserve_status.as_ref()?;
    let mut items = labels(a, s, en)
        .filter(|(_, w)| {
            if a.reserve_blocked {
                !w.assigned_allowed
            } else if relevant(a) {
                w.cause.is_some()
            } else {
                true
            }
        })
        .map(|(label, _)| label)
        .collect::<Vec<_>>();
    if a.pace_uses_reserve()
        && [a.reserve_5h, a.reserve_7d]
            .into_iter()
            .any(|n| (1..100).contains(&n))
    {
        items.push(
            if en {
                "Speed plan includes reserves below 100%"
            } else {
                "속도 계획에서 100% 미만 예약분도 사용"
            }
            .into(),
        );
    }
    if items.is_empty() {
        return None;
    }
    if relevant(a) {
        items.push(outcome(a, s, en).into());
        if s.inflight > 0 {
            items.push(if en {
                format!("{} in flight", s.inflight)
            } else {
                format!("{}건 처리 중", s.inflight)
            });
        }
    }
    Some(items.join(" · "))
}
pub fn detail(a: &Account) -> Option<String> {
    if !relevant(a) {
        return None;
    }
    let s = a.reserve_status.as_ref()?;
    let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
    let mut lines = labels(a, s, en)
        .map(|(label, w)| {
            let text = if pending(w) {
                if en {
                    "Waiting for a fresh reading"
                } else {
                    "사용량 재확인 필요"
                }
            } else if w.cause.is_none() {
                if en {
                    "Not blocking"
                } else {
                    "기준에 따른 제한 없음"
                }
            } else if !w.assigned_allowed {
                if en {
                    "Blocks new chats and the next request in existing chats"
                } else {
                    "새 대화와 기존 대화의 다음 요청 중단"
                }
            } else if !w.new_allowed {
                if en {
                    "Only previously assigned chats pass this check"
                } else {
                    "이미 배정된 대화만 기준 통과"
                }
            } else if en {
                "New and existing chats pass this check"
            } else {
                "새 대화와 기존 대화 모두 기준 통과"
            };
            format!("{label} · {text}")
        })
        .collect::<Vec<_>>();
    lines.push(if en {
        format!(
            "Last check · {} in flight, including connection attempts",
            s.inflight
        )
    } else {
        format!(
            "마지막 확인 기준 · 처리 중인 요청 {}건 (연결·재시도 포함)",
            s.inflight
        )
    });
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn account() -> Account {
        serde_json::from_value(serde_json::json!({
            "id":"mock","provider":"codex","health":{"kind":"ready"},"user_state":"active",
            "pool_eligible":true,"reserve_5h":30,"active_sessions":8,
            "reserve_status":{"short":{"flexible":true,"cause":"crossed","new_allowed":true,"assigned_allowed":true},"weekly":null,"inflight":0}
        })).unwrap()
    }
    #[test]
    fn reserve_status_distinguishes_active_assigned_and_inflight() {
        let mut a = account();
        let summary_ko = |a: &Account| summary(a, false).unwrap();
        assert_eq!(summary_ko(&a), "5시간 30% 유연 · 새 대화도 허용");
        a.reserve_status
            .as_mut()
            .unwrap()
            .short
            .as_mut()
            .unwrap()
            .new_allowed = false;
        assert_eq!(summary_ko(&a), "5시간 30% 유연 · 기존 대화만 허용");
        a.reserve_status.as_mut().unwrap().inflight = 2;
        a.reserve_7d = 15;
        a.reserve_blocked = true;
        a.reserve_status.as_mut().unwrap().weekly = Some(AdminReserveWindow {
            flexible: false,
            new_allowed: false,
            assigned_allowed: false,
            cause: Some("crossed".to_owned()),
        });
        assert_eq!(
            summary_ko(&a),
            "주간 15% 고정 · 다음 요청 차단 · 2건 처리 중"
        );
        assert_eq!(app(&a).unwrap()["assigned_allowed"], false);
        assert_eq!(app(&a).unwrap()["new_allowed"], false);
        assert!(summary(&a, true).unwrap().contains("Weekly 15% fixed"));
    }
    #[test]
    fn reserve_status_offline_does_not_repeat_old_permission() {
        let input = r#"{"accounts":[{"provider":"codex","id":"c","user_state":"active","health":{"kind":"ready"},"reserve_5h":30,"pool_eligible":true,"reserve_status":{"short":{"cause":"crossed","flexible":true,"new_allowed":true,"assigned_allowed":true},"inflight":2}}]}"#;
        let now = std::time::SystemTime::now();
        let online = project_with_connection(input, now, &[], true).unwrap();
        assert!(relevant(&online.raw.accounts[0]));
        let offline = project_with_connection(input, now, &[], false).unwrap();
        assert!(offline.raw.accounts[0].reserve_status.is_none());
    }
    #[test]
    fn reserve_status_pending_and_other_stops_never_promise_new_work() {
        let mut a = account();
        a.drain = true;
        assert!(summary(&a, true).unwrap().contains("Existing chats only"));
        a.user_state = "paused".into();
        assert!(!summary(&a, true).unwrap().contains("chats"));
        a.reserve_blocked = true;
        let w = a.reserve_status.as_mut().unwrap().short.as_mut().unwrap();
        w.cause = Some("stale".into());
        w.new_allowed = false;
        w.assigned_allowed = false;
        assert!(summary(&a, false).unwrap().contains("확인 전 보류"));
        a.reserve_status = None;
        assert!(app(&a).is_none() && summary(&a, false).is_none());
    }
}
