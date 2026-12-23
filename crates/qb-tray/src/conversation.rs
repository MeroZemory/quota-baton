//! Shared reading of the dashboard snapshot. A binding change is not a response.
use crate::{
    dashboard_model::{DashboardView, EventRow, SessionRow},
    i18n::{UiLanguage, language},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    pub title: String,
    pub subtitle: String,
    pub items: Vec<Item>,
    pub affected: usize,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub identity: String,
    pub status: String,
    pub reason: String,
    pub action: String,
    pub note: String,
    pub waiting: bool,
}

fn local(ko: &'static str, en: &'static str) -> &'static str {
    if language() == UiLanguage::En { en } else { ko }
}
impl Feed {
    pub fn flyout(mut self) -> Self {
        let limit = if self.affected == 0 {
            3
        } else {
            self.affected.min(5)
        };
        if self.affected > limit {
            self.subtitle
                .push_str(local(" · 전체는 앱에서", " · More in the app"));
        }
        self.items.truncate(limit);
        self.affected = self.affected.min(limit);
        self
    }
    pub fn loading() -> Self {
        Self {
            title: local("대화 확인 중", "Checking conversations").into(),
            subtitle: local(
                "계정과 잔여량은 바로 볼 수 있습니다.",
                "You can still view accounts and quotas.",
            )
            .into(),
            ..Default::default()
        }
    }
    pub fn unavailable() -> Self {
        Self {
            title: local("대화 상태 확인 불가", "Conversation status unavailable").into(),
            subtitle: local(
                "현재 배정과 대기를 확인할 수 없습니다.",
                "Assignments and waits could not be verified.",
            )
            .into(),
            ..Default::default()
        }
    }
}
fn row_item(row: &SessionRow, duplicate: bool) -> Item {
    Item {
        id: row.id.clone(),
        name: row.label.clone(),
        identity: format!(
            "{} · {}",
            row.account_provider,
            if duplicate { &row.id } else { &row.short_id }
        ),
        status: row.account.clone(),
        reason: row.client.clone(),
        action: row.activity.clone(),
        note: if !row.quota_wait_known {
            local("대기 상태 확인 전", "Wait status unknown").into()
        } else {
            String::new()
        },
        waiting: false,
    }
}

pub fn project(view: &DashboardView) -> Feed {
    if !view.connection.core_ok {
        return Feed::unavailable();
    }
    if view.flat.is_empty() && view.data_at.is_none() && view.overview_waits.is_empty() {
        return Feed::loading();
    }
    let mut moves: BTreeMap<&str, &EventRow> = BTreeMap::new();
    for event in view.recent.iter().filter(|e| {
        e.move_count > 0
            && e.at
                .is_some_and(|at| at >= view.clock.day_start && at <= view.clock.utc())
    }) {
        for id in event
            .session
            .iter()
            .chain(event.moved_sessions.iter().map(|(id, _)| id))
        {
            let known = moves.entry(id.as_str()).or_insert(event);
            if (event.at, event.seq) > (known.at, known.seq) {
                *known = event;
            }
        }
    }
    let mut names = BTreeSet::new();
    let mut duplicate = BTreeSet::new();
    for row in &view.flat {
        if !names.insert(&row.short_id) {
            duplicate.insert(&row.short_id);
        }
    }
    let mut rows: Vec<_> = view.flat.iter().collect();
    rows.sort_by_key(|s| std::cmp::Reverse(s.last_used));
    let mut items = Vec::new();
    let mut changed = Vec::new();
    let mut other = Vec::new();
    let mut sources = BTreeSet::new();
    for row in rows {
        let mut item = row_item(row, duplicate.contains(&row.short_id));
        if row.quota_wait_known
            && let Some(w) = row.quota_wait.as_ref().filter(|w| w.waiting > 0)
        {
            item.waiting = true;
            item.status = if w.reset_at > view.clock.utc() {
                let when = view.clock.time(Some(w.reset_at));
                if language() == UiLanguage::En {
                    format!("Waiting until {when}")
                } else {
                    format!("{when}까지 대기")
                }
            } else {
                local("초기화 확인 중", "Checking the reset").into()
            };
            item.reason = format!(
                "{} · {}",
                row.account,
                local(
                    "이 대화의 요청은 초기화 대기 중",
                    "This conversation is waiting for reset"
                )
            );
            item.action = local("지금은 기다리세요", "Wait for now").into();
            item.note = local(
                "오류로 끝났다면 초기화 뒤 이 대화에서 다시 요청",
                "If it ends in error, retry in this conversation after reset.",
            )
            .into();
            sources.insert(format!("{} · {}", row.account_provider, row.account));
            items.push(item);
        } else if let Some(event) = moves.get(row.id.as_str()) {
            let from = event
                .account_label
                .as_deref()
                .unwrap_or(local("출발 계정 미확인", "Source unknown"));
            let to = event
                .destination
                .as_deref()
                .unwrap_or(local("도착 계정 미확인", "Destination unknown"));
            item.status = format!("{} {from} → {to}", local("배정", "Assignment"));
            item.reason = if language() == UiLanguage::En {
                format!("Reassigned at {}", event.time)
            } else {
                format!("{}에 배정 변경됨", event.time)
            };
            item.action = local(
                "이 대화에서 응답 확인",
                "Check the reply in this conversation",
            )
            .into();
            item.note = local("전송·응답 미확인", "Send and reply unconfirmed").into();
            sources.insert(format!("{} · {from}", row.account_provider));
            changed.push(item);
        } else {
            other.push(item)
        }
    }
    let waits = items.len();
    let reassigned = changed.len();
    items.extend(changed);
    let affected = items.len();
    items.extend(other);
    let en = language() == UiLanguage::En;
    let title = if affected > 0 {
        local("지금 확인할 대화", "Conversations to check")
    } else if items.is_empty() {
        local("연결된 대화 없음", "No conversations connected")
    } else {
        local("최근 대화", "Recent conversations")
    };
    let mut subtitle = if affected > 0 {
        let prefix = if sources.len() == 1 {
            format!("{} · ", sources.first().unwrap())
        } else {
            String::new()
        };
        if en {
            format!("{prefix}{waits} waiting · {reassigned} reassigned today")
        } else {
            format!("{prefix}대기 {waits} · 오늘 배정 변경 {reassigned}")
        }
    } else if items.is_empty() {
        local(
            "연결된 대화가 여기에 표시됩니다.",
            "Connected conversations appear here.",
        )
        .into()
    } else if en {
        format!(
            "{} conversations · {}",
            items.len(),
            view.clock.stamp(view.data_at)
        )
    } else {
        format!(
            "대화 {}개 · {}",
            items.len(),
            view.clock.stamp(view.data_at)
        )
    };
    if view.truncated || view.activity_truncated {
        subtitle.push_str(local(" · 일부 기록만 표시", " · Partial history"));
    }
    Feed {
        title: title.into(),
        subtitle,
        items,
        affected,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dashboard_fixtures as f, dashboard_model as m, state::DashboardState};
    #[test]
    fn distinct_ids_share_names_but_not_outcomes() {
        let mut data = f::snapshot();
        let first = data.sessions.sessions[0].clone();
        let mut second = first.clone();
        second.id = "efa123000002".into();
        second.quota_wait_known = true;
        second.quota_wait = Some(m::QuotaWait {
            waiting: 1,
            reset_at: f::clock().utc() + chrono::Duration::hours(1),
        });
        let mut third = second.clone();
        third.id = "efa123000003".into();
        third.quota_wait_known = false;
        data.sessions.sessions = vec![first.clone(), second.clone(), third.clone()];
        data.activity = vec![m::ActivityEvent {
            kind: "quota_reached".into(),
            ts: Some(f::clock().utc()),
            account: Some(first.account.clone()),
            data: m::ActivityData {
                sessions: vec![first.id.clone()],
                moved_groups: Some(2),
                sessions_truncated: true,
                ..Default::default()
            },
            ..Default::default()
        }];
        let mut state = DashboardState::default();
        state.range = crate::state::Range::All;
        let mut v = m::project(&data, &mut state, &f::clock());
        let f = project(&v);
        assert_eq!(f.affected, 2);
        assert_eq!(f.items[0].id, second.id);
        assert!(f.items[0].identity.contains(&second.id));
        assert!(f.items[0].waiting);
        assert_eq!(f.items[1].id, first.id);
        assert!(
            f.items[1]
                .status
                .contains(local("도착 계정 미확인", "Destination unknown"))
        );
        assert!(f.items[1].note.contains(local("미확인", "unconfirmed")));
        assert!(!f.items[2].waiting);
        v.connection.core_ok = false;
        assert_eq!(project(&v), Feed::unavailable());
    }
}
