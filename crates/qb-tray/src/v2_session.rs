//! Pure open-lifetime state. Native callbacks own the I/O and overlay ownership.

use super::v2;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub id: String,
    pub provider: String,
    pub disabled_on_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub id: String,
    pub nonce: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnTo {
    List,
    Menu(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditsDialog {
    pub id: String,
    pub return_to: ReturnTo,
}

#[derive(Clone, Copy)]
pub enum ActionFailure {
    Failed,
    UsageWait { retry_at: Option<Duration> },
}

impl ActionFailure {
    fn message(self, now: Duration) -> Option<String> {
        let english = crate::i18n::language() == crate::i18n::UiLanguage::En;
        match self {
            Self::Failed => Some(crate::i18n::static_text("요청을 처리하지 못했습니다").into()),
            Self::UsageWait { retry_at: None } => {
                Some(crate::i18n::static_text("잠시 후 다시 시도해 주세요").into())
            }
            Self::UsageWait { retry_at: Some(at) } => {
                let left = at.checked_sub(now)?;
                if left.is_zero() {
                    return None;
                }
                let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
                let (m, s) = (seconds / 60, seconds % 60);
                let delay = match (english, m, s) {
                    (true, 0, _) => format!("{s}s"),
                    (true, _, 0) => format!("{m}m"),
                    (true, _, _) => format!("{m}m {s}s"),
                    (false, 0, _) => format!("{s}초"),
                    (false, _, 0) => format!("{m}분"),
                    (false, _, _) => format!("{m}분 {s}초"),
                };
                Some(if english {
                    format!("Refresh usage in {delay}")
                } else {
                    format!("{delay} 후 사용량 새로고침")
                })
            }
        }
    }
}

#[derive(Default)]
pub struct Session {
    pub open: bool,
    pub slots: Vec<Slot>,
    /// Only manual choices live across close/open; auto recommendations do not.
    pub manual_expansion: BTreeMap<String, bool>,
    pub expansion: BTreeMap<String, bool>,
    pub credits_dialog: Option<CreditsDialog>,
    pub reset_credits: crate::client::reset_credits::Consent,
    pending: BTreeMap<String, u64>,
    pending_actions: BTreeMap<String, (u64, String)>,
    errors: BTreeMap<String, (Duration, ActionFailure)>,
    next_nonce: u64,
}

fn slots(view: &v2::View) -> Vec<Slot> {
    view.sections
        .iter()
        .flat_map(|section| {
            section
                .rows
                .iter()
                .map(|row| (row, false))
                .chain(section.disabled_rows.iter().map(|row| (row, true)))
                .map(|(row, disabled)| Slot {
                    id: row.raw.id.clone(),
                    provider: section.provider.clone(),
                    disabled_on_open: disabled,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

impl Session {
    pub fn show(&mut self, view: &v2::View) {
        self.open = true;
        if self.slots.is_empty() {
            self.slots = slots(view);
        } else {
            self.update(view);
        }
        for section in &view.sections {
            if let Some(&manual) = self.manual_expansion.get(&section.provider) {
                self.expansion.insert(section.provider.clone(), manual);
            } else {
                self.expansion
                    .entry(section.provider.clone())
                    .or_insert(section.auto_expand_recommended);
            }
        }
        self.credits_dialog = None;
    }
    pub fn hide(&mut self) {
        self.reset_credits.cancel();
        self.open = false;
        self.credits_dialog = None;
    }
    pub fn update(&mut self, view: &v2::View) {
        if !self.open {
            return;
        }
        // The flyout may open before its first core snapshot. Initialize new
        // provider recommendations once without replacing open/manual choices.
        for section in &view.sections {
            let initial = self
                .manual_expansion
                .get(&section.provider)
                .copied()
                .unwrap_or(section.auto_expand_recommended);
            self.expansion
                .entry(section.provider.clone())
                .or_insert(initial);
        }
        let current = slots(view);
        let ids: BTreeSet<_> = current.iter().map(|slot| slot.id.clone()).collect();
        // Keep the order only within the same provider and display group.
        // Accounts crossing a group boundary are new arrivals in that group.
        self.slots.retain(|old| {
            current.iter().any(|next| {
                !old.disabled_on_open
                    && next.id == old.id
                    && next.provider == old.provider
                    && next.disabled_on_open == old.disabled_on_open
            })
        });
        for slot in current {
            if !self.slots.iter().any(|old| old.id == slot.id) {
                self.slots.push(slot);
            }
        }
        if self
            .credits_dialog
            .as_ref()
            .is_some_and(|dialog| !ids.contains(dialog.id.as_str()))
        {
            self.credits_dialog = None;
        }
        self.pending.retain(|id, _| ids.contains(id.as_str()));
        self.pending_actions
            .retain(|id, _| ids.contains(id.as_str()));
        self.errors.retain(|id, _| ids.contains(id.as_str()));
    }
    /// A late worker load must never replace a choice made on the UI thread.
    pub fn restore_excluded_preference(&mut self, expanded: bool) -> bool {
        if self.manual_expansion.contains_key(v2::EXCLUDED_GROUP_KEY) {
            return false;
        }
        self.set_expanded(v2::EXCLUDED_GROUP_KEY, expanded);
        true
    }
    pub fn set_expanded(&mut self, provider: &str, expanded: bool) {
        self.manual_expansion.insert(provider.into(), expanded);
        self.expansion.insert(provider.into(), expanded);
    }
    pub fn begin(&mut self, id: &str) -> Option<Ticket> {
        if self.pending.contains_key(id) {
            return None;
        }
        self.next_nonce = self.next_nonce.checked_add(1)?;
        let ticket = Ticket {
            id: id.into(),
            nonce: self.next_nonce,
        };
        self.pending.insert(ticket.id.clone(), ticket.nonce);
        self.pending_actions.remove(id);
        self.errors.remove(id);
        Some(ticket)
    }
    pub fn complete(&mut self, ticket: &Ticket, failed: bool, now: Duration) -> bool {
        self.complete_action(ticket, failed.then_some(ActionFailure::Failed), now)
    }
    pub fn complete_action(
        &mut self,
        ticket: &Ticket,
        failure: Option<ActionFailure>,
        now: Duration,
    ) -> bool {
        if self.pending.get(&ticket.id) != Some(&ticket.nonce) {
            return false;
        }
        self.pending.remove(&ticket.id);
        self.pending_actions.remove(&ticket.id);
        if let Some(failure) = failure {
            self.errors.insert(
                ticket.id.clone(),
                (now.saturating_add(Duration::from_secs(10)), failure),
            );
        }
        true
    }
    pub fn pending(&self, id: &str) -> bool {
        self.pending.contains_key(id)
    }
    pub fn tag_action(&mut self, ticket: &Ticket, action: &str) -> bool {
        if self.pending.get(&ticket.id) != Some(&ticket.nonce) {
            return false;
        }
        self.pending_actions
            .insert(ticket.id.clone(), (ticket.nonce, action.into()));
        true
    }
    pub fn pending_action(&self, id: &str) -> Option<&str> {
        self.pending_actions
            .get(id)
            .filter(|(nonce, _)| self.pending.get(id) == Some(nonce))
            .map(|(_, action)| action.as_str())
    }
    pub fn pending_ids(&self) -> BTreeSet<String> {
        self.pending.keys().cloned().collect()
    }
    pub fn error(&self, id: &str, now: Duration) -> Option<String> {
        let &(until, failure) = self.errors.get(id)?;
        if now >= until {
            return None;
        }
        failure.message(now)
    }
    /// Opening a confirmation never yields a mutation; no remembered consent.
    pub fn ask_credits(&mut self, view: &v2::View, id: &str, return_to: ReturnTo) -> bool {
        let current = view.raw.accounts.iter().find(|a| a.id == id);
        if self.pending(id) || !current.is_some_and(|a| a.provider == "codex" && !a.allow_credits) {
            return false;
        }
        self.credits_dialog = Some(CreditsDialog {
            id: id.into(),
            return_to,
        });
        true
    }
    pub fn cancel_credits(&mut self) -> Option<CreditsDialog> {
        self.credits_dialog.take()
    }
    /// Caller PATCHes true only for this explicit confirm result, then refreshes
    /// the checked state before completing its ticket. Off bypasses this method.
    pub fn confirm_credits(&mut self, view: &v2::View) -> Option<(CreditsDialog, Ticket)> {
        let dialog = self.credits_dialog.take()?;
        if !view
            .raw
            .accounts
            .iter()
            .any(|a| a.id == dialog.id && a.provider == "codex" && !a.allow_credits)
        {
            return None;
        }
        let ticket = self.begin(&dialog.id)?;
        Some((dialog, ticket))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn view(allow: bool, disabled: bool) -> v2::View {
        v2::project(&serde_json::json!({"pools":{"codex":{"eligible":0}},"accounts":[{"id":"synthetic-codex","provider":"codex","email":"sample@example.invalid","user_state":if disabled {"disabled"} else {"active"},"allow_credits":allow,"health":{"kind":"cooling","reason":"quota","scope":"account","until":"2099-01-01T00:00:00Z"}}]}).to_string(), std::time::SystemTime::now()).unwrap()
    }
    fn projected(accounts: Vec<serde_json::Value>) -> v2::View {
        v2::project(
            &serde_json::json!({"accounts": accounts}).to_string(),
            std::time::SystemTime::now(),
        )
        .unwrap()
    }
    fn account(id: &str, state: &str, health: &str, active: u32) -> serde_json::Value {
        serde_json::json!({"id":id,"provider":"codex","label":id,"plan":"plus",
            "user_state":state,"health":{"kind":health},"active_sessions":active})
    }
    fn group_ids(s: &Session, provider: &str) -> Vec<String> {
        s.slots
            .iter()
            .filter(|slot| slot.provider == provider)
            .map(|slot| slot.id.clone())
            .collect()
    }
    #[test]
    fn pause_reopen_new_rows_and_independent_exclusions_keep_expected_membership_and_order() {
        let initial = projected(vec![
            account("a", "active", "ready", 2),
            account("b", "active", "ready", 1),
            account("off", "disabled", "ready", 0),
        ]);
        let mut s = Session::default();
        s.show(&initial);
        s.expansion.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
        let original = group_ids(&s, "codex");
        let mut drained = account("b", "active", "ready", 10);
        drained["drain"] = true.into();
        let paused = projected(vec![
            account("a", "paused", "ready", 0),
            drained,
            account("new", "active", "ready", 20),
            account("off", "disabled", "ready", 0),
        ]);
        s.update(&paused);
        let order = group_ids(&s, "codex");
        assert_eq!(&order[..original.len()], original.as_slice());
        assert_eq!(order.last().unwrap(), "new");
        s.hide();
        s.show(&paused);
        assert_eq!(group_ids(&s, "codex"), order);
        assert!(s.expansion[v2::EXCLUDED_GROUP_KEY]);
        let blocked = projected(vec![
            account("a", "paused", "needs_relogin", 0),
            account("b", "active", "ready", 0),
            account("new", "active", "ready", 0),
            account("off", "disabled", "ready", 0),
        ]);
        s.update(&blocked);
        assert_eq!(group_ids(&s, v2::EXCLUDED_GROUP_KEY), vec!["a", "off"]);
        let recovered = projected(vec![
            account("a", "paused", "ready", 0),
            account("b", "active", "ready", 0),
            account("new", "active", "ready", 0),
            account("off", "disabled", "ready", 0),
        ]);
        s.update(&recovered);
        assert_eq!(group_ids(&s, "codex"), vec!["b", "new", "a"]);
        let disabled = projected(vec![
            account("a", "disabled", "ready", 0),
            account("b", "active", "ready", 0),
            account("new", "active", "ready", 0),
            account("off", "disabled", "ready", 0),
        ]);
        s.update(&disabled);
        assert_eq!(group_ids(&s, v2::EXCLUDED_GROUP_KEY), vec!["a", "off"]);
        s.update(&recovered);
        assert_eq!(group_ids(&s, "codex"), vec!["b", "new", "a"]);
    }
    #[test]
    fn repeated_request_is_rejected_until_matching_completion_then_retry_is_allowed() {
        let mut s = Session::default();
        let first = s.begin("a").unwrap();
        assert!(s.begin("a").is_none());
        assert!(s.begin("b").is_some());
        assert!(s.complete(&first, true, Duration::ZERO));
        assert!(s.error("a", Duration::ZERO).is_some());
        let retry = s.begin("a").unwrap();
        assert!(!s.complete(&first, false, Duration::ZERO));
        assert!(s.pending("a"));
        assert!(s.complete(&retry, false, Duration::ZERO));
    }
    #[test]
    fn every_enable_needs_explicit_confirm_cancel_mutates_nothing_and_off_needs_no_consent() {
        let mut s = Session::default();
        let v = view(false, false);
        s.show(&v);
        assert!(s.ask_credits(&v, "synthetic-codex", ReturnTo::List));
        assert!(s.cancel_credits().is_some());
        assert!(!s.pending("synthetic-codex"));
        assert!(s.confirm_credits(&v).is_none());
        for _ in 0..2 {
            assert!(s.ask_credits(
                &v,
                "synthetic-codex",
                ReturnTo::Menu("menu:synthetic-codex:0".into())
            ));
            let (_, ticket) = s.confirm_credits(&v).unwrap();
            assert!(!s.ask_credits(&v, "synthetic-codex", ReturnTo::List));
            assert!(s.complete(&ticket, false, Duration::ZERO));
            assert!(s.confirm_credits(&v).is_none());
        }
        assert!(!s.ask_credits(&view(true, false), "synthetic-codex", ReturnTo::List));
        let off = s.begin("synthetic-codex").unwrap();
        assert!(s.credits_dialog.is_none());
        assert!(s.complete(&off, false, Duration::ZERO));
    }
    #[test]
    fn late_first_snapshot_initializes_global_collapse_and_keeps_manual_choice() {
        let empty = v2::project("{}", std::time::SystemTime::now()).unwrap();
        let mut session = Session::default();
        session.show(&empty);
        let blocked = view(false, true);
        session.update(&blocked);
        assert_eq!(session.expansion.get(v2::EXCLUDED_GROUP_KEY), Some(&false));
        session.set_expanded(v2::EXCLUDED_GROUP_KEY, true);
        session.update(&blocked);
        assert_eq!(session.expansion.get(v2::EXCLUDED_GROUP_KEY), Some(&true));
        assert!(!session.slots.is_empty());
    }
    #[test]
    fn recovery_updates_membership_immediately_and_keeps_manual_expansion() {
        let mut s = Session::default();
        s.show(&view(false, true));
        assert!(s.slots[0].disabled_on_open);
        s.set_expanded(v2::EXCLUDED_GROUP_KEY, false);
        s.update(&view(false, false));
        assert!(!s.slots[0].disabled_on_open);
        assert_eq!(s.slots[0].provider, "codex");
        assert!(!s.expansion[v2::EXCLUDED_GROUP_KEY]);
        s.hide();
        s.show(&view(false, false));
        assert!(!s.slots[0].disabled_on_open);
        assert_eq!(s.manual_expansion.get(v2::EXCLUDED_GROUP_KEY), Some(&false));
    }
    #[test]
    fn stale_completion_does_not_clear_a_new_ticket_and_failure_expires_after_ten_seconds() {
        let mut s = Session::default();
        let first = s.begin("id").unwrap();
        assert!(s.complete(&first, false, Duration::ZERO));
        let next = s.begin("id").unwrap();
        assert!(!s.complete(&first, true, Duration::ZERO));
        assert!(s.pending("id"));
        assert!(s.complete(&next, true, Duration::from_secs(5)));
        assert!(s.error("id", Duration::from_secs(14)).is_some());
        assert!(s.error("id", Duration::from_secs(15)).is_none());
    }
    #[test]
    fn pending_toggle_tag_belongs_only_to_its_ticket() {
        let mut s = Session::default();
        let first = s.begin("id").unwrap();
        assert!(s.tag_action(&first, "credits"));
        assert_eq!(s.pending_action("id"), Some("credits"));
        assert!(s.complete(&first, false, Duration::ZERO));
        assert_eq!(s.pending_action("id"), None);
        let next = s.begin("id").unwrap();
        assert!(s.tag_action(&next, "drain"));
        assert!(!s.tag_action(&first, "credits"));
        assert_eq!(s.pending_action("id"), Some("drain"));
    }
    #[test]
    fn usage_retry_notice_counts_down_without_stale_tickets_or_disabling_other_accounts() {
        let mut session = Session::default();
        let wait = ActionFailure::UsageWait {
            retry_at: Some(Duration::from_secs(142)),
        };
        let first = session.begin("a").unwrap();
        assert!(session.complete_action(&first, Some(wait), Duration::ZERO));
        assert_eq!(
            session.error("a", Duration::ZERO).as_deref(),
            Some("2분 22초 후 사용량 새로고침")
        );
        assert!(session.error("b", Duration::ZERO).is_none());
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(
                session.error("a", Duration::from_millis(1400)).as_deref(),
                Some("Refresh usage in 2m 21s")
            );
        });
        assert!(session.error("a", Duration::from_secs(10)).is_none());
        let next = session.begin("a").unwrap();
        assert!(!session.complete_action(&first, Some(wait), Duration::from_secs(140)));
        assert!(session.pending("a"));
        assert!(session.complete_action(&next, Some(wait), Duration::from_secs(141)));
        assert!(
            session
                .error("a", Duration::from_millis(141999))
                .unwrap()
                .contains("1초")
        );
        assert!(session.error("a", Duration::from_secs(142)).is_none());
    }
    #[test]
    fn r16_failed_action_reason_localizes_without_changing_expiry() {
        let mut session = Session::default();
        let ticket = session.begin("sample-acct").unwrap();
        assert!(session.complete(&ticket, true, Duration::ZERO));
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(
                session
                    .error("sample-acct", Duration::from_secs(9))
                    .as_deref(),
                Some("Request failed")
            );
            assert_eq!(session.error("sample-acct", Duration::from_secs(10)), None);
        });
        assert_eq!(
            session
                .error("sample-acct", Duration::from_secs(9))
                .as_deref(),
            Some("요청을 처리하지 못했습니다")
        );
    }
}
