//! Standing, explicitly opted-in authority. Scheduling never creates a manual
//! preview or a commit token. Both paths share the same fenced redemption.
use super::*;
use book::{Book, Pending, Permission, Plan};
use chrono::Duration as Delta;
use qb_proto::reset_automation::{self as wire, Action, Change, Event, Kind, Status};
use std::sync::atomic::AtomicBool;

mod book;
mod eligibility;
mod schedule;
pub(super) use schedule::Ticket;

pub(in crate::quota) struct Runtime {
    #[cfg(test)]
    pub(in crate::quota) scheduled_steps: std::sync::atomic::AtomicUsize,
    owner: u64,
    ticking: tokio::sync::Mutex<()>,
    failed: AtomicBool,
    clock: Mutex<Option<(DateTime<Utc>, std::time::Instant)>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            scheduled_steps: Default::default(),
            owner: rand::random(),
            ticking: Default::default(),
            failed: AtomicBool::new(false),
            clock: Default::default(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Time {
    verify_server: bool,
    #[cfg(test)]
    fixed: Option<DateTime<Utc>>,
}

impl Time {
    pub(super) fn now(self) -> DateTime<Utc> {
        #[cfg(test)]
        if let Some(at) = self.fixed {
            return at;
        }
        Utc::now()
    }
}

fn binding(a: &Account) -> String {
    // Rotation of an access token or descriptive plan metadata must not move
    // consent to another user, organization or source.
    let bytes = serde_json::to_vec(&(&a.id, &a.identity, &a.source, &a.label, &a.email));
    bytes
        .map(|v| format!("{:x}", Sha256::digest(v)))
        .unwrap_or_default()
}

fn allowed(a: &Account) -> bool {
    reset_account_allowed(a)
        && a.user_state == UserState::Active
        && !a.drain
        && !a.auth_probe_pending
        && a.auth_failures == 0
        && !a.token_meta.refresh_uncertain
        && matches!(
            a.health,
            Health::Ready
                | Health::Cooling {
                    reason: HealthReason::Quota | HealthReason::Rate,
                    ..
                }
        )
        && matches!(
            (&a.identity, a.provider),
            (Identity::Codex { .. }, Provider::Codex) | (Identity::Claude { .. }, Provider::Claude)
        )
}

fn check_server_date(date: Option<&str>, now: DateTime<Utc>) -> Result<(), Error> {
    let server = date
        .and_then(|s| DateTime::parse_from_rfc2822(s).ok())
        .ok_or(Error::Unavailable)?;
    if now
        .signed_duration_since(server.with_timezone(&Utc))
        .num_seconds()
        .abs()
        > 30
    {
        return Err(Error::Stale);
    }
    Ok(())
}

impl UsagePoller {
    // Clock continuity alone is insufficient after a restart. Only the
    // provider's own fresh, authenticated GET can corroborate the local clock.
    pub(super) async fn check_automation_date(
        &self,
        time: Time,
        response: &reqwest::Response,
        id: &str,
    ) -> Result<(), Error> {
        if !time.verify_server {
            return Ok(());
        }
        let date = response
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|d| d.to_str().ok());
        let now = Utc::now();
        let result = check_server_date(date, now);
        if result == Err(Error::Stale) {
            let id = id.to_owned();
            self.edit_automation(move |b| {
                b.trip(now, &id, Kind::ClockStop);
                Ok(())
            })
            .await?;
        }
        result
    }

    async fn automation_book(&self) -> Result<Book, Error> {
        let home = self.store.home().to_owned();
        crate::boxes::spawn_blocking(move || Book::snapshot(&home))
            .await
            .map_err(|_| Error::Unavailable)?
    }

    async fn edit_automation<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Book) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let store = self.store.clone();
        let result = crate::boxes::spawn_blocking(move || {
            if store.writes_stopped() {
                return Err(Error::Unavailable);
            }
            Book::transact(store.home(), f).map(|(value, _)| value)
        })
        .await
        .map_err(|_| Error::Unavailable)?;
        if matches!(result, Err(Error::Unavailable | Error::Unknown)) {
            self.automation.failed.store(true, Ordering::Release);
        }
        result
    }

    pub(crate) async fn automation_status(&self) -> Result<Status, Error> {
        let store = self.store.clone();
        let accounts = crate::boxes::spawn_blocking(move || store.list())
            .await
            .map_err(|_| Error::Unavailable)?
            .map_err(|_| Error::Unavailable)?;
        let now = Utc::now();
        let mut book = match self.automation_book().await {
            Ok(b) if !self.automation.failed.load(Ordering::Acquire) => b,
            _ => Book {
                warning: Some(Kind::StorageStop),
                ..Default::default()
            },
        };
        book.recover(self.automation.owner, now);
        let blocked_until = book
            .until()
            .filter(|t| *t > now && book.warning.is_some())
            .map(|t| t.to_rfc3339());
        let accounts = accounts
            .iter()
            .map(|a| {
                let key = binding(a);
                let slot = book.enabled.get(&a.id).filter(|p| p.binding == key);
                let label = match (a.label.trim(), a.email.trim()) {
                    ("", "") => a.id.clone(),
                    ("", email) => email.to_owned(),
                    (label, email) if email.is_empty() || label == email => label.to_owned(),
                    (label, email) => format!("{label} · {email}"),
                };
                wire::Account {
                    id: a.id.clone(),
                    label,
                    provider: a.provider.as_str().to_owned(),
                    enabled: slot.is_some(),
                    allowed: allowed(a)
                        && !key.is_empty()
                        && book.warning != Some(Kind::StorageStop),
                    binding: key,
                    expires_at: slot
                        .and_then(|p| p.expires)
                        .filter(|t| *t > now)
                        .map(|t| t.to_rfc3339()),
                }
            })
            .collect();
        Ok(Status {
            revision: book.revision,
            accounts,
            events: book.events.into(),
            warning: book.warning,
            blocked_until,
        })
    }

    pub(crate) async fn change_automation(
        self: &Arc<Self>,
        change: Change,
    ) -> Result<Status, Error> {
        let admission = self.reset_credits.admit()?;
        let poller = self.clone();
        crate::boxes::spawn(async move {
            let _admission = admission;
            let owner = poller.automation.owner;
            let once = if let Action::EnableOnce {
                ref grant_sha256,
                ref expires_at,
                ..
            } = change.action
            {
                let expires = expires_at
                    .parse::<DateTime<Utc>>()
                    .map_err(|_| Error::Stale)?;
                if grant_sha256.len() != 64
                    || !grant_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    || expires <= Utc::now() + Delta::minutes(9)
                {
                    return Err(Error::Stale);
                }
                Some((grant_sha256.clone(), expires))
            } else {
                None
            };
            if let Action::Enable {
                ref account,
                binding: ref key,
                ref consent,
            }
            | Action::EnableOnce {
                ref account,
                binding: ref key,
                ref consent,
                ..
            } = change.action
            {
                if !matches!(consent.as_str(), "동의합니다" | "I agree")
                    || key.len() != 64
                    || poller.automation.failed.load(Ordering::Acquire)
                {
                    return Err(Error::Stale);
                }
                let a = poller.load(account).await.map_err(|_| Error::Ineligible)?;
                if !allowed(&a)
                    || &binding(&a) != key
                    || (once.is_some() && a.provider != Provider::Codex)
                {
                    return Err(Error::Ineligible);
                }
                if poller.reset_fence(account, None).await?.is_some_and(|f| {
                    f.outcome == ResetCreditOutcome::Unknown
                        || f.identity != a.identity.canonical_key()
                }) {
                    return Err(Error::Unknown);
                }
            }
            poller
                .edit_automation(move |b| {
                    let now = Utc::now();
                    b.recover(owner, now);
                    if !matches!(change.action, Action::StopAll) && b.revision != change.revision {
                        return Err(Error::Stale);
                    }
                    match change.action {
                        Action::Enable {
                            account, binding, ..
                        }
                        | Action::EnableOnce {
                            account, binding, ..
                        } => {
                            if b.pending.is_some()
                                || (b.warning.is_some() && b.locked_out(now))
                                || b.enabled.len() >= 128
                                || b.enabled
                                    .get(&account)
                                    .is_some_and(|p| p.binding == binding)
                            {
                                return Err(Error::Busy);
                            }
                            b.warning = None;
                            let generation = b.advance();
                            b.enabled.insert(
                                account,
                                Permission {
                                    binding,
                                    generation,
                                    next: DateTime::<Utc>::MIN_UTC,
                                    expires: once.as_ref().map(|(_, at)| *at),
                                    once_sha256: once.map(|(hash, _)| hash),
                                    plan: None,
                                },
                            );
                        }
                        Action::Disable { account } => {
                            b.enabled.remove(&account);
                            b.advance();
                        }
                        Action::StopAll => {
                            b.enabled.clear();
                            b.notice(now, "", None, Kind::Stopped);
                        }
                    }
                    Ok(())
                })
                .await?;
            poller.automation_status().await
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    pub(in crate::quota) fn forget_automation(&self, id: &str) {
        let home = self.store.home();
        if Book::snapshot(home).is_ok_and(|b| !b.enabled.contains_key(id)) {
            return;
        }
        if Book::transact(home, |b| {
            if b.enabled.remove(id).is_some() {
                b.advance();
            }
            Ok(())
        })
        .is_err()
        {
            self.automation.failed.store(true, Ordering::Release)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d38_server_clock_must_confirm_the_local_clock_even_after_restart() {
        let ts = Utc::now();
        let date = ts.to_rfc2822();
        assert!(check_server_date(Some(&date), ts).is_ok());
        assert_eq!(
            check_server_date(Some(&date), ts + Delta::minutes(5)),
            Err(Error::Stale)
        );
        assert_eq!(
            check_server_date(Some(&date), ts - Delta::minutes(5)),
            Err(Error::Stale)
        );
        assert_eq!(check_server_date(None, ts), Err(Error::Unavailable));
        assert_eq!(
            check_server_date(Some("invalid"), ts),
            Err(Error::Unavailable)
        );
    }
}
