//! Watches the automatic use of reset credits and tells the user about it. IO
//! stays off the UI thread. The app window changes the settings; this only reads.
use chrono::{DateTime, Local, Utc};
use qb_proto::reset_automation::{Account, Kind, Status};
use qb_tray::{
    client::{AdminClient, reset_automation::Alerts},
    i18n,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::mpsc,
    time::{Duration, Instant},
};

thread_local! { static MODEL: RefCell<Model> = RefCell::new(Model::default()); }
#[derive(Default)]
struct Model {
    status: Option<Status>,
    receiver: Option<mpsc::Receiver<Result<Status, ()>>>,
    last_request: Option<Instant>,
    received: Option<Instant>,
    alerts: Alerts,
    notices: VecDeque<(qb_proto::reset_automation::Event, String)>,
    last_notice: Option<Instant>,
}
fn tr(ko: &'static str, en: &'static str) -> &'static str {
    if i18n::language() == i18n::UiLanguage::En {
        en
    } else {
        ko
    }
}
fn account_label(status: &Status, account: &Account) -> String {
    if status.accounts.iter().any(|other| {
        other.id != account.id && other.provider == account.provider && other.label == account.label
    }) {
        format!("{} · {}", account.label, account.id)
    } else {
        account.label.clone()
    }
}
fn event_label(status: &Status, id: &str) -> String {
    status
        .accounts
        .iter()
        .find(|a| a.id == id)
        .map(|a| account_label(status, a))
        .unwrap_or_else(|| {
            if id.is_empty() {
                tr("전체 계정", "All accounts")
            } else {
                tr("이전 계정", "Previous account")
            }
            .to_owned()
        })
}
fn continuing_warning(
    status: &Status,
    event: &qb_proto::reset_automation::Event,
    now: DateTime<Utc>,
) -> bool {
    status.warning == Some(event.kind)
        && !DateTime::parse_from_rfc3339(&event.at)
            .is_ok_and(|at| (0..600).contains(&now.signed_duration_since(at).num_seconds()))
}

fn warning_text(event: &qb_proto::reset_automation::Event) -> String {
    let reason = match event.kind {
        Kind::RapidStop => tr(
            "1시간 내 두 번째 사용 시도 차단",
            "Second attempt within one hour blocked",
        ),
        Kind::StorageStop => tr("안전 기록 확인 필요", "Check the safety record"),
        Kind::UncertainStop => tr("이전 사용 결과 확인 필요", "Check the previous attempt"),
        Kind::ClockStop => tr("시계 변경 감지", "Clock change detected"),
        Kind::Stopped => tr("사용자가 중지함", "Stopped by user"),
        other => kind(other),
    };
    if let Ok(at) = DateTime::parse_from_rfc3339(&event.at)
        && at <= Utc::now()
    {
        format!(
            "{} · {reason}",
            at.with_timezone(&Local).format("%Y-%m-%d %H:%M")
        )
    } else {
        reason.to_owned()
    }
}

fn notice_text(event: &qb_proto::reset_automation::Event, label: &str) -> String {
    let label: String = label.chars().take(64).collect();
    if event.kind == Kind::Scheduled
        && let Some(expiry) = event
            .expires_at
            .as_deref()
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
    {
        let expiry = expiry.with_timezone(&Local);
        let when = expiry - chrono::Duration::minutes(5);
        return format!(
            "{label}\n{} {} · {} {}\n{}",
            when.format("%H:%M"),
            tr("자동 사용 예정", "planned use"),
            expiry.format("%H:%M"),
            tr("만료", "expiry"),
            tr(
                "사용 직전에 조건을 다시 확인합니다. 설정에서 중지할 수 있습니다.",
                "Conditions will be checked again. Stop automatic use in settings."
            )
        );
    }
    format!("{label}\n{}", kind(event.kind))
}
fn kind(value: Kind) -> &'static str {
    match value {
        Kind::Scheduled => tr(
            "만료 10분 전 알림 · 조건이 유지되면 만료 5분 전에 사용",
            "10-minute warning · conditional use 5 minutes before expiry",
        ),
        Kind::Used => tr("리셋권 1개 사용 완료", "Used one reset credit"),
        Kind::LowBenefit => tr(
            "사용하지 않음 · 초기화할 한도의 사용률 5% 미만",
            "Skipped · relevant limit usage below 5%",
        ),
        Kind::Changed => tr(
            "취소됨 · 계정·리셋권·한도 변경 또는 예정 시각 지남",
            "Cancelled · account, credit or limit changed, or lead time missed",
        ),
        Kind::Unavailable => tr(
            "사용하지 않음 · 최신 상태 확인 실패",
            "Skipped · fresh verification failed",
        ),
        Kind::NotApplied => tr(
            "초기화가 적용되지 않음 · 확인 필요",
            "Reset was not applied · check required",
        ),
        Kind::RapidStop => tr(
            "자동 사용 모두 중지 · 1시간 내 두 번째 시도 차단",
            "All automation stopped · second attempt within one hour blocked",
        ),
        Kind::UncertainStop => tr(
            "자동 사용 모두 중지 · 사용 결과 확인 불가",
            "All automation stopped · outcome uncertain",
        ),
        Kind::StorageStop => tr(
            "자동 사용 모두 중지 · 안전 기록을 읽거나 저장할 수 없음",
            "All automation stopped · safety record could not be saved",
        ),
        Kind::ClockStop => tr(
            "자동 사용 모두 중지 · 시계 변경 감지",
            "All automation stopped · clock change detected",
        ),
        Kind::Stopped => tr(
            "사용자가 자동 사용을 모두 중지함",
            "User stopped all automatic use",
        ),
    }
}
impl Model {
    fn request(&mut self) {
        if self.receiver.is_some() {
            return;
        }
        self.last_request = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        std::thread::spawn(move || {
            let result = (|| {
                let client = AdminClient::from_home().map_err(|_| ())?;
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| ())?;
                runtime.block_on(async { client.reset_automation().await.map_err(|_| ()) })
            })();
            let _ = tx.send(result);
        });
    }
}

pub(super) fn tick() {
    // This runs on its own timer independently of flyout visibility.
    MODEL.with(|slot| {
        let mut m = slot.borrow_mut();
        let result = m.receiver.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            Err(mpsc::TryRecvError::Empty) => None,
        });
        if let Some(result) = result {
            m.receiver = None;
            m.received = result.is_ok().then(Instant::now);
            m.status = result.ok();
            if let Some(status) = m.status.clone() {
                for event in m.alerts.fresh(&status, Utc::now()) {
                    let label = event_label(&status, &event.account);
                    m.notices.push_back((event, label));
                }
            }
        }
        if m.last_request
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            m.request();
        }
        if m.received
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(30))
        {
            m.received = None;
        }
    });
}

pub(super) fn take_notice() -> Option<crate::notices::AutomationNotice> {
    MODEL.with(|slot| {
        let mut m = slot.try_borrow_mut().ok()?;
        if m.last_notice
            .is_some_and(|at| at.elapsed() < Duration::from_secs(8))
        {
            return None;
        }
        while let Some((event, label)) = m.notices.pop_front() {
            let continuing = m
                .status
                .as_ref()
                .is_some_and(|s| continuing_warning(s, &event, Utc::now()));
            if continuing {
                if m.received
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
                {
                    continue;
                }
                return Some(crate::notices::AutomationNotice {
                    title: tr(
                        "리셋권 자동 사용 중지 상태 유지",
                        "Automatic reset credit use remains off",
                    ),
                    text: warning_text(&event),
                    forced: matches!(
                        event.kind,
                        Kind::RapidStop | Kind::UncertainStop | Kind::StorageStop | Kind::ClockStop
                    ),
                });
            }
            if event.kind == Kind::Scheduled {
                let valid = m.status.as_ref().is_some_and(|status| {
                    !status.events.iter().any(|newer| {
                        newer.account == event.account && newer.sequence > event.sequence
                    }) && status.accounts.iter().any(|a| {
                        a.id == event.account
                            && a.enabled
                            && a.allowed
                            && a.expires_at == event.expires_at
                    })
                }) && event
                    .expires_at
                    .as_deref()
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| {
                        let left = at.signed_duration_since(Utc::now()).num_seconds();
                        left > 300 && left <= 600
                    });
                if !valid
                    || m.received
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
                {
                    continue;
                }
            } else if !DateTime::parse_from_rfc3339(&event.at).is_ok_and(|at| {
                (0..600).contains(&Utc::now().signed_duration_since(at).num_seconds())
            }) {
                continue;
            }
            m.last_notice = Some(Instant::now());
            return Some(crate::notices::AutomationNotice {
                title: tr("리셋권 자동 사용", "Automatic reset credit use"),
                text: notice_text(&event, &label),
                forced: matches!(
                    event.kind,
                    Kind::RapidStop | Kind::UncertainStop | Kind::StorageStop | Kind::ClockStop
                ),
            });
        }
        None
    })
}

#[cfg(test)]
fn tick_model() -> Option<(String, bool)> {
    tick();
    take_notice().map(|n| (n.text, n.forced))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn status() -> Status {
        Status {
            revision: 3,
            accounts: vec![Account {
                id: "cx-fake".into(),
                binding: "fake-binding".into(),
                label: "Synthetic long account label · fake@example.invalid".into(),
                provider: "codex".into(),
                enabled: false,
                allowed: true,
                expires_at: None,
            }],
            events: vec![],
            warning: None,
            blocked_until: None,
        }
    }
    #[test]
    fn d38_restarted_tray_distinguishes_existing_stop_from_new_attempt() {
        let mut s = status();
        let now = Utc::now();
        s.warning = Some(Kind::RapidStop);
        let at = now - chrono::Duration::days(6);
        s.events.push(qb_proto::reset_automation::Event {
            sequence: 2,
            at: at.to_rfc3339(),
            account: "cx-fake".into(),
            expires_at: None,
            kind: Kind::RapidStop,
        });
        let e = Alerts::default().fresh(&s, now).remove(0);
        assert!(continuing_warning(&s, &e, now));
        assert!(
            warning_text(&e).contains(
                &at.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            )
        );
        assert!(!continuing_warning(&s, &e, at));
        s.warning = None;
        assert!(!continuing_warning(&s, &e, now));
    }

    #[test]
    fn d38_monitor_alerts_without_any_window() {
        let now = Utc::now();
        let mut s = status();
        s.accounts[0].enabled = true;
        s.accounts[0].expires_at = Some((now + chrono::Duration::minutes(10)).to_rfc3339());
        s.events.push(qb_proto::reset_automation::Event {
            sequence: 1,
            at: now.to_rfc3339(),
            account: "cx-fake".into(),
            expires_at: s.accounts[0].expires_at.clone(),
            kind: Kind::Scheduled,
        });
        let (tx, rx) = mpsc::channel();
        MODEL.with(|slot| {
            *slot.borrow_mut() = Model {
                receiver: Some(rx),
                last_request: Some(Instant::now()),
                ..Default::default()
            };
        });
        tx.send(Ok(s)).unwrap();
        let (notice, forced) = tick_model().expect("the warning needs no window");
        assert!(notice.contains("fake@example.invalid"));
        assert!(!forced);
        assert!(tick_model().is_none());
        MODEL.with(|slot| *slot.borrow_mut() = Model::default());
    }
}
