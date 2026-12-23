//! What part of the snapshot a reader asks for. No native calls or I/O.
use crate::dashboard_model::{EventRow, Session};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProviderFilter {
    #[default]
    All,
    Claude,
    Codex,
}
impl ProviderFilter {
    pub fn matches(self, p: &str) -> bool {
        match self {
            Self::All => true,
            Self::Claude => p == "claude",
            Self::Codex => p == "codex",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Range {
    Active,
    #[default]
    Hour,
    Today,
    All,
}
impl Range {
    pub fn empty_title(self) -> &'static str {
        match self {
            Self::Active => crate::i18n::static_text("현재 활성 세션이 없습니다"),
            Self::Hour => {
                crate::i18n::static_text("최근 1시간 동안 quota-baton을 거친 세션이 없습니다")
            }
            Self::Today => crate::i18n::static_text("오늘 quota-baton을 거친 세션이 없습니다"),
            Self::All => crate::i18n::static_text("연결된 세션이 없습니다"),
        }
    }
    pub const ALL: [Self; 4] = [Self::Active, Self::Hour, Self::Today, Self::All];
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => crate::i18n::static_text("활성만"),
            Self::Hour => crate::i18n::static_text("최근 1시간"),
            Self::Today => crate::i18n::static_text("오늘"),
            Self::All => crate::i18n::static_text("연결된 전체"),
        }
    }
    pub fn query(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Hour => "hour",
            Self::Today => "today",
            Self::All => "all",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventFilter {
    #[default]
    Notable,
    Tasks,
    Moves,
    Pacing,
    Credits,
    Tokens,
    All,
}
impl EventFilter {
    pub const ALL: [Self; 7] = [
        Self::Notable,
        Self::Tasks,
        Self::Moves,
        Self::Pacing,
        Self::Credits,
        Self::Tokens,
        Self::All,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Notable => crate::i18n::static_text("중요한 일"),
            Self::Tasks => crate::i18n::static_text("할 일"),
            Self::Moves => crate::i18n::static_text("한도·계정 전환"),
            Self::Pacing => crate::i18n::static_text("속도 조절"),
            Self::Credits => crate::i18n::static_text("크레딧"),
            Self::Tokens => crate::i18n::static_text("토큰·로그인"),
            Self::All => crate::i18n::static_text("모든 일"),
        }
    }
    pub fn matches(self, e: &EventRow) -> bool {
        match self {
            Self::All => true,
            Self::Notable => e.notable,
            Self::Tokens => matches!(e.kind.as_str(), "token_refresh" | "linked_reload" | "login"),
            _ => e.category == self,
        }
    }
}
#[derive(Clone, Debug)]
pub struct DashboardState {
    pub provider: ProviderFilter,
    pub range: Range,
    pub search: String,
    pub account_filter: Option<String>,
    pub event_filter: EventFilter,
    pub event_days: u8,
    pub event_search: String,
    /// Rows whose urgency may be changed: exactly one usable routing record.
    pub(crate) session_actions: BTreeSet<String>,
}
impl Default for DashboardState {
    fn default() -> Self {
        Self {
            provider: Default::default(),
            range: Default::default(),
            search: String::new(),
            account_filter: None,
            event_filter: Default::default(),
            event_days: 2,
            event_search: String::new(),
            session_actions: BTreeSet::new(),
        }
    }
}
impl DashboardState {
    pub(crate) fn refresh_session_actions(&mut self, sessions: &[Session], available: bool) {
        self.session_actions.clear();
        // Bounded like the policy store. Duplicated display IDs are ambiguous.
        if !available || sessions.len() > 20_000 {
            return;
        }
        let mut seen = BTreeSet::new();
        for session in sessions {
            if !seen.insert(session.id.as_str()) {
                self.session_actions.remove(&session.id);
                continue;
            }
            if session.id.len() == 12
                && session
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && session.routing.as_ref().is_some_and(|r| r.usable())
            {
                self.session_actions.insert(session.id.clone());
            }
        }
    }
    pub(crate) fn session_urgency_enabled(&self, row_id: &str) -> bool {
        self.session_actions.contains(row_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard_model::{SessionRouting, SessionsResponse};
    fn session(row: &str, action: &str) -> Session {
        serde_json::from_value(serde_json::json!({
            "id":row, "provider":"codex",
            "routing":{"action_id":action,"mode":"recover","on_5h_limit":"wait"}
        }))
        .unwrap()
    }
    #[test]
    fn n5c_urgency_legacy_unknown_offline_and_removed_rows_have_no_authority() {
        let valid = session("111111111111", &"a".repeat(64));
        let route = |action: String, limit: &str, mode: &str| {
            Some(SessionRouting {
                action_id: action,
                on_5h_limit: limit.into(),
                mode: mode.into(),
            })
        };
        for routing in [
            None,
            route(valid.id.clone(), "wait", "recover"),
            route("A".repeat(64), "wait", "recover"),
            route("a".repeat(64), "future", "recover"),
            route("a".repeat(64), "wait", "future"),
        ] {
            let mut row = valid.clone();
            row.routing = routing;
            let mut state = DashboardState::default();
            state.refresh_session_actions(&[row.clone()], true);
            assert!(!state.session_urgency_enabled(&row.id));
        }
        let mut state = DashboardState::default();
        state.refresh_session_actions(std::slice::from_ref(&valid), true);
        assert!(state.session_urgency_enabled(&valid.id));
        assert!(
            !state.session_urgency_enabled(&"a".repeat(64)),
            "action ID is not a display-row lookup"
        );
        state.refresh_session_actions(std::slice::from_ref(&valid), false);
        assert!(!state.session_urgency_enabled(&valid.id));
        state.refresh_session_actions(&[], true);
        assert!(!state.session_urgency_enabled(&valid.id));
        for copies in [2, 3] {
            state.refresh_session_actions(&vec![valid.clone(); copies], true);
            assert!(
                !state.session_urgency_enabled(&valid.id),
                "duplicate display ID cannot choose authority"
            );
        }
        let legacy: SessionsResponse =
            serde_json::from_value(serde_json::json!({"sessions":[{"id":"111111111111"}]}))
                .unwrap();
        assert!(legacy.sessions[0].routing.is_none());
    }
}
