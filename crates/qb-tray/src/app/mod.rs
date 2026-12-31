//! The app window's data interface: the facts the page shows and the fixed list
//! of changes it may ask for. No window, no web view and no listener here; the
//! `quota-baton-app` process carries requests from its own page to [`Host::api`].
#[cfg(windows)]
pub mod geometry;
#[cfg(windows)]
pub mod link;
mod ops;
pub(crate) use ops::LiveSettings as TrayPlanSettings;
pub mod view;

use crate::{
    client::{
        AdminClient, ClientError, StateWarning,
        reset_credits::{self as credits, ActionError, Consent},
    },
    dashboard_model::{Clock, Connection, DashboardSnapshot},
    i18n::{self, UiLanguage},
    state::Range,
    v2,
};
use chrono::Utc;
use ops::{Failure, LiveSettings, Login, Op, Outcome};
use qb_core::paid::{PaidKeyView, PaidVault};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};
use zeroize::Zeroize;

/// Largest request body the page may send.
pub const LIMIT: usize = 64 * 1024;
const HISTORY_EVERY: Duration = Duration::from_secs(30);

/// Where the window opens, or goes when it is already open.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "page", rename_all = "snake_case", deny_unknown_fields)]
pub enum Route {
    Accounts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        add: Option<Add>,
        /// Which subscription the user already chose to add.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<Provider>,
    },
    Conversations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<String>,
    },
    Usage {},
    Activity {},
    Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        section: Option<Section>,
    },
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Add {
    Subscription,
    Key,
    /// Signs in again to the account the route names.
    Relogin,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
    Codex,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Display,
    Placement,
    Pace,
    Alerts,
    Stop,
    Files,
}
impl Route {
    fn accounts(account: Option<String>, key: Option<String>, add: Option<Add>) -> Self {
        Self::Accounts {
            account,
            key,
            add,
            provider: None,
        }
    }
    pub fn dashboard() -> Self {
        Self::accounts(None, None, None)
    }
    pub fn account(id: impl Into<String>) -> Self {
        Self::accounts(Some(id.into()), None, None)
    }
    pub fn key(id: impl Into<String>) -> Self {
        Self::accounts(None, Some(id.into()), None)
    }
    pub fn add_key() -> Self {
        Self::accounts(None, None, Some(Add::Key))
    }
    pub fn add_subscription(provider: Option<Provider>) -> Self {
        Self::Accounts {
            account: None,
            key: None,
            add: Some(Add::Subscription),
            provider,
        }
    }
    pub fn relogin(id: impl Into<String>) -> Self {
        Self::accounts(Some(id.into()), None, Some(Add::Relogin))
    }
    pub fn conversation(id: impl Into<String>) -> Self {
        Self::Conversations {
            conversation: Some(id.into()),
        }
    }
    pub fn settings() -> Self {
        Self::Settings { section: None }
    }
    /// The only way in from another process: names of screens and plain IDs.
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > 512 {
            return None;
        }
        let route: Self = serde_json::from_str(text).ok()?;
        let plain = |id: &Option<String>| id.as_deref().is_none_or(ops::plain_id);
        let valid = match &route {
            Self::Accounts {
                account,
                key,
                add,
                provider,
            } => {
                plain(account)
                    && plain(key)
                    && (provider.is_none() || *add == Some(Add::Subscription))
                    && matches!(
                        (account, key, add),
                        (_, None, None)
                            | (None, Some(_), None)
                            | (None, None, Some(Add::Subscription | Add::Key))
                            | (Some(_), None, Some(Add::Relogin))
                    )
            }
            Self::Conversations { conversation } => plain(conversation),
            Self::Usage {} | Self::Activity {} | Self::Settings { .. } => true,
        };
        valid.then_some(route)
    }
}
impl std::fmt::Display for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&serde_json::to_string(self).map_err(|_| std::fmt::Error)?)
    }
}

/// What only the tray can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayRequest {
    Takeover,
    OpenConfig,
    OpenLogs,
}

/// The process around the page.
pub trait Shell: Send + Sync {
    /// Something was saved: the tray reads its state and language again.
    fn settings_changed(&self, english: bool);
    fn open_tray(&self, request: TrayRequest) -> bool;
    /// Opens a sign-in page in the default browser.
    fn open_url(&self, url: &str) -> bool;
    /// The page holds input that is not saved yet.
    fn unsaved(&self, dirty: bool);
    fn close(&self);
}

#[derive(Clone)]
struct Facts {
    snapshot: DashboardSnapshot,
    settings: Arc<LiveSettings>,
    auto: Option<Arc<qb_proto::reset_automation::Status>>,
    paid_revision: Option<String>,
    keys: Arc<Vec<PaidKeyView>>,
    guard: Option<view::MoveGuard>,
}

#[derive(Default)]
struct Cache {
    facts: Option<Arc<Facts>>,
    history_at: Option<Instant>,
}

pub struct Host {
    home: PathBuf,
    shell: Arc<dyn Shell>,
    cache: tokio::sync::Mutex<Cache>,
    /// One change at a time. Stopping paid use does not wait for it.
    writing: tokio::sync::Mutex<()>,
    resets: Mutex<Consent>,
    login: tokio::sync::Mutex<Option<Login>>,
    route: Mutex<Option<Route>>,
    language: Mutex<UiLanguage>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Host {
    pub fn new(home: PathBuf, route: Option<Route>, shell: Arc<dyn Shell>) -> Self {
        let language = qb_core::config::Config::load(&home)
            .map(|c| c.ui.language)
            .unwrap_or_default();
        Self {
            home,
            shell,
            cache: Default::default(),
            writing: Default::default(),
            resets: Default::default(),
            login: Default::default(),
            route: Mutex::new(route),
            language: Mutex::new(language),
        }
    }

    pub fn client(&self) -> Option<AdminClient> {
        AdminClient::from_home_path(&self.home).ok()
    }

    /// Remembers where the page should go; the page takes it with `route`.
    pub fn go(&self, route: Route) {
        *locked(&self.route) = Some(route);
    }

    /// Wakes the page when the core reports a change: at most once a second,
    /// every minute for the clock, and every five seconds while the core is away.
    pub async fn watch(&self, wake: impl Fn()) {
        const APART: Duration = Duration::from_secs(1);
        const CLOCK: Duration = Duration::from_secs(60);
        const RETRY: Duration = Duration::from_secs(5);
        loop {
            let stream = match self.client() {
                Some(client) => client.events().await.ok(),
                None => None,
            };
            if let Some(mut stream) = stream.filter(|r| r.status().is_success()) {
                wake();
                let mut woke = tokio::time::Instant::now();
                let mut waiting = false;
                loop {
                    let next = woke + if waiting { APART } else { CLOCK };
                    match tokio::time::timeout_at(next, stream.chunk()).await {
                        // A comment only keeps the connection open.
                        Ok(Ok(Some(chunk))) => waiting |= !chunk.starts_with(b":"),
                        Ok(_) => break,
                        Err(_) => {
                            wake();
                            woke = tokio::time::Instant::now();
                            waiting = false;
                        }
                    }
                }
            }
            wake();
            tokio::time::sleep(RETRY).await;
        }
    }

    fn speak<T>(&self, f: impl FnOnce() -> T) -> T {
        let language = *locked(&self.language);
        i18n::with_language(language, f)
    }

    fn connected(&self) -> Outcome<AdminClient> {
        self.client().ok_or(Failure::new("core_unavailable"))
    }

    /// One request of the page. The body is wiped after decoding because it may
    /// hold a pasted key; nothing of it is logged or sent back.
    pub async fn api(&self, mut body: Vec<u8>) -> Value {
        let request = if body.len() > LIMIT {
            Err(Failure::new("too_large"))
        } else {
            ops::decode(&body)
        };
        body.zeroize();
        let result = match request {
            Ok(request) => self.run(request).await,
            Err(failure) => Err(failure),
        };
        result.unwrap_or_else(|failure| failure.json())
    }

    async fn run(&self, request: ops::Request) -> Outcome<Value> {
        let revision = request.revision.as_deref();
        let paid = request.paid_revision.as_deref();
        match request.op {
            Op::Connect => {
                let route = locked(&self.route).take();
                Ok(match self.refresh(true).await {
                    Ok(facts) => {
                        json!({"ok": true, "state": self.state(&facts), "route": route})
                    }
                    // The window still opens in the user's language and theme.
                    Err(failure) => json!({
                        "ok": true, "lost": failure.code, "route": route,
                        "state": self.state(&self.speak(|| self.offline())),
                    }),
                })
            }
            Op::Route => Ok(json!({"ok": true, "route": locked(&self.route).take()})),
            Op::Read => {
                let facts = self.refresh(false).await?;
                Ok(json!({"ok": true, "state": self.state(&facts)}))
            }
            Op::History => {
                let facts = self.refresh(true).await?;
                Ok(self.speak(|| {
                    json!({"ok": true, "data": view::history(&facts.snapshot, &Clock::local_now())})
                }))
            }
            Op::Activity(a) => {
                if !(1..=7).contains(&a.days) {
                    return Err(Failure::new("invalid"));
                }
                let facts = self.facts().await?;
                let page = self
                    .connected()?
                    .dashboard_activity(a.days)
                    .await
                    .map_err(ops::read_error)?;
                let mut snapshot = facts.snapshot.clone();
                snapshot.activity = page.events;
                snapshot.activity_truncated = page.truncated;
                Ok(self.speak(|| {
                    json!({"ok": true, "data": view::activity(&snapshot, &Clock::local_now(), a.days)})
                }))
            }
            // The core's sums already have the page's shape and carry no words.
            Op::Consumption(a) => {
                let path = format!("/admin/v1/consumption?range={}", a.range.name());
                match self.connected()?.get::<Value>(&path).await {
                    Ok(data) => Ok(json!({"ok": true, "data": data})),
                    // A core from before this count.
                    Err(ClientError::Http(reqwest::StatusCode::NOT_FOUND)) => {
                        Ok(json!({"ok": true, "data": null}))
                    }
                    Err(error) => Err(ops::read_error(error)),
                }
            }
            Op::Conversation(a) => {
                let facts = self.facts().await?;
                match self.connected()?.dashboard_session(&a.id).await {
                    Ok(detail) => Ok(self.speak(|| {
                        json!({"ok": true, "data": view::conversation(&facts.snapshot, &Clock::local_now(), &detail)})
                    })),
                    Err(ClientError::Http(reqwest::StatusCode::NOT_FOUND)) => {
                        Ok(json!({"ok": true, "data": {"expired": true}}))
                    }
                    Err(ClientError::AccountAction(_)) => Err(Failure::new("invalid")),
                    Err(error) => Err(ops::read_error(error)),
                }
            }
            op @ (Op::Display(_)
            | Op::TrayLimits(_)
            | Op::Privacy(_)
            | Op::Notifications(_)
            | Op::Placement(_)
            | Op::CodexPace(_)
            | Op::AccountSpeed(_)
            | Op::AccountSpread(_)) => {
                let _one = self.writing.lock().await;
                let result = ops::settings(&self.connected()?, &op, revision).await;
                self.saved(result, json!({})).await
            }
            Op::Reserve(a) => {
                let _one = self.writing.lock().await;
                let result = ops::reserve(&self.connected()?, &a, revision).await;
                self.saved(result, json!({})).await
            }
            Op::Account(a) => {
                let _one = if a.operation == ops::Operation::CreditsOff {
                    None
                } else {
                    Some(self.writing.lock().await)
                };
                let client = self.connected()?;
                let result = self.localized(ops::account(&client, &a, revision)).await;
                self.saved(result, json!({})).await
            }
            Op::AccountDelete(a) => {
                let _one = self.writing.lock().await;
                let result = ops::delete(&self.connected()?, &a).await;
                self.saved(result, json!({})).await
            }
            Op::Training(a) => {
                let data = ops::training(&self.connected()?, &a).await?;
                Ok(json!({"ok": true, "data": data}))
            }
            Op::TrainingSet(a) => {
                let _one = self.writing.lock().await;
                match ops::set_training(&self.connected()?, &a).await {
                    Ok(now) => self.saved(Ok(()), json!({"training": now})).await,
                    Err(failure) => self.saved(Err(failure), json!({})).await,
                }
            }
            Op::ConversationUrgent(a) => {
                let _one = self.writing.lock().await;
                let facts = self.facts().await?;
                // The action belongs to the conversation the user is looking at.
                if !facts.snapshot.sessions.sessions.iter().any(|s| {
                    s.id == a.id
                        && s.routing
                            .as_ref()
                            .is_some_and(|r| r.action_id == a.action_id)
                }) {
                    return Err(Failure::new("conflict"));
                }
                let result = ops::urgent(&self.connected()?, &a).await;
                self.saved(result, json!({})).await
            }
            Op::ResetRefresh(a) => {
                let _one = self.writing.lock().await;
                self.reset_read(&a.id, None, false).await
            }
            Op::ResetPreview(a) => {
                let _one = self.writing.lock().await;
                self.reset_read(&a.id, a.grant_id, true).await
            }
            Op::ResetUse(a) => {
                let _one = self.writing.lock().await;
                self.reset_use(a).await
            }
            Op::ResetAuto(a) => {
                let _one = if a.action == ops::AutoAction::StopAll {
                    None
                } else {
                    Some(self.writing.lock().await)
                };
                let result = ops::reset_auto(&self.connected()?, &a).await;
                self.saved(result, json!({})).await
            }
            Op::LoginStart(a) => {
                let mut held = self.login.lock().await;
                if held.as_ref().is_some_and(|l| l.status == "pending") {
                    return Err(Failure::new("login_busy"));
                }
                let login = ops::login_start(&self.connected()?, a).await?;
                let reply = json!({"login": login.json()});
                *held = Some(login);
                drop(held);
                self.answer(reply).await
            }
            Op::LoginOpen(a) => {
                let held = self.login.lock().await;
                let login = held
                    .as_ref()
                    .filter(|l| l.id == a.id)
                    .ok_or(Failure::new("expired"))?;
                let url = login.openable().ok_or(Failure::new("expired"))?;
                if !self.shell.open_url(url) {
                    return Err(Failure::new("other"));
                }
                let reply = json!({"login": login.json()});
                drop(held);
                self.answer(reply).await
            }
            Op::LoginStatus(a) => self.login_now(&a.id, false).await,
            Op::LoginCancel(a) => self.login_now(&a.id, true).await,
            op @ (Op::KeyDisable(_) | Op::KeysDisableAll) => self.key(op, paid).await,
            op @ (Op::KeyAdd(_)
            | Op::KeyVerify(_)
            | Op::KeyEnable(_)
            | Op::KeyCaps(_)
            | Op::KeyRecover(_)) => {
                let _one = self.writing.lock().await;
                self.key(op, paid).await
            }
            Op::OpenFile(a) => {
                self.tray(match a.which {
                    ops::FileKind::Config => TrayRequest::OpenConfig,
                    ops::FileKind::Logs => TrayRequest::OpenLogs,
                })
                .await
            }
            Op::OpenTray(a) => match a.which {
                ops::TrayView::Takeover => self.tray(TrayRequest::Takeover).await,
            },
            Op::Ui(a) => {
                if let Some(dirty) = a.dirty {
                    self.shell.unsaved(dirty);
                }
                if a.close {
                    self.shell.close();
                }
                Ok(json!({"ok": true}))
            }
        }
    }

    /// Runs a future whose errors carry a sentence, in the page's language.
    async fn localized(&self, work: impl Future<Output = Outcome<()>>) -> Outcome<()> {
        // The language is thread-local, so it is set around every poll.
        let mut work = std::pin::pin!(work);
        std::future::poll_fn(|cx| self.speak(|| work.as_mut().poll(cx))).await
    }

    async fn tray(&self, request: TrayRequest) -> Outcome<Value> {
        if !self.shell.open_tray(request) {
            return Err(Failure::new("tray_unavailable"));
        }
        self.answer(json!({})).await
    }

    async fn key(&self, op: Op, revision: Option<&str>) -> Outcome<Value> {
        let vault = PaidVault::new(&self.home);
        let result = ops::key(&vault, op, revision).await;
        // Registered but not enabled is a saved change with a problem.
        if let Err(failure) = &result
            && failure.code == "key_registered_not_enabled"
        {
            let mut reply = failure.json();
            if let Ok(facts) = self.refresh(false).await {
                reply["state"] = self.state(&facts);
            }
            self.changed();
            return Ok(reply);
        }
        let mut reply = self.saved(result, json!({})).await?;
        if reply["state"].is_null() {
            // Keys are stored on this PC, so they are known without the core.
            reply["state"] = self.state(&self.keys_now().await);
            reply["lost"] = "core_unavailable".into();
        }
        Ok(reply)
    }

    /// The last facts with the key storage as it is now.
    async fn keys_now(&self) -> Facts {
        let now = self.speak(|| self.offline());
        match self.cache.lock().await.facts.as_deref() {
            Some(old) => Facts {
                keys: now.keys,
                paid_revision: now.paid_revision,
                ..old.clone()
            },
            None => now,
        }
    }

    fn changed(&self) {
        self.shell
            .settings_changed(*locked(&self.language) == UiLanguage::En);
    }

    /// After a change: read what is true now, then tell the tray.
    async fn saved(&self, result: Outcome<()>, extra: Value) -> Outcome<Value> {
        match result {
            Ok(()) => {
                let reply = self.answer(extra).await;
                self.changed();
                reply
            }
            Err(failure) => {
                if failure.unknown {
                    self.changed();
                }
                Err(failure)
            }
        }
    }

    /// The change is done even when reading afterwards fails: `state` is null.
    async fn answer(&self, mut extra: Value) -> Outcome<Value> {
        let state = match self.refresh(false).await {
            Ok(facts) => self.state(&facts),
            Err(_) => Value::Null,
        };
        extra["ok"] = true.into();
        extra["state"] = state;
        Ok(extra)
    }

    async fn login_now(&self, id: &str, cancel: bool) -> Outcome<Value> {
        let mut held = self.login.lock().await;
        let login = held
            .as_mut()
            .filter(|l| l.id == id)
            .ok_or(Failure::new("expired"))?;
        let before = login.status;
        let client = self.connected()?;
        if cancel {
            ops::login_cancel(&client, login).await?;
        } else {
            ops::login_status(&client, login).await?;
        }
        let ended = before == "pending" && login.status != "pending";
        let mut reply = json!({"login": login.json()});
        drop(held);
        if !ended && !cancel {
            reply["ok"] = true.into();
            return Ok(reply);
        }
        let reply = self.answer(reply).await;
        self.changed();
        reply
    }

    /// Checks one account's reset credits, and with `preview` prepares using
    /// one. Nothing is spent here.
    async fn reset_read(&self, id: &str, grant: Option<String>, preview: bool) -> Outcome<Value> {
        let facts = self.refresh(false).await?;
        let row = account_row(&facts, id)?;
        if self.speak(|| v2::reset_credit_account_refusal(&row.raw).is_some()) {
            return Err(Failure::new("reset_refused"));
        }
        let provider = row.raw.provider.clone();
        let generation = {
            let mut consent = locked(&self.resets);
            if let Some(grant) = &grant
                && !consent.can_select(id, grant)
            {
                return Err(Failure::new("preview_expired"));
            }
            consent
                .begin_with_inventory(id, true, row.raw.reset_credits.as_ref())
                .ok_or(Failure::new("busy"))?
        };
        let result = self
            .reset_flow(id, &provider, grant, preview, generation)
            .await;
        if result.is_err() {
            // However it failed, the next check may start.
            locked(&self.resets).finish_read(id, generation, None);
        }
        let reply = result?;
        self.answer(reply).await
    }

    async fn reset_flow(
        &self,
        id: &str,
        provider: &str,
        grant: Option<String>,
        preview: bool,
        generation: u64,
    ) -> Outcome<Value> {
        let client = self.connected()?;
        let inventory = client
            .refresh_reset_credits(id)
            .await
            .map_err(|e| reset_error(&e))?;
        locked(&self.resets).refreshed(id, provider, &inventory);
        if !preview {
            locked(&self.resets).finish_read(id, generation, None);
            return Ok(json!({}));
        }
        if locked(&self.resets).unknown.contains_key(id) {
            return Err(Failure::new("reset_unknown"));
        }
        // Several Claude credits: the user picks one, then previews that one.
        if grant.is_none()
            && inventory
                .claude
                .as_ref()
                .is_some_and(|c| c.grants.len() > 1)
        {
            let mut consent = locked(&self.resets);
            consent.finish_read(id, generation, None);
            consent.offer_choices(id, generation, &inventory);
            let claude = inventory.claude.as_ref().expect("checked above");
            return self.speak(|| {
                let best = credits::claude_recommendation(&inventory, Utc::now());
                Ok(json!({"choices": claude.grants.iter().map(|g| json!({
                    "id": g.id,
                    "label": credits::claude_label(g),
                    "detail": credits::claude_choice_detail(&inventory, g),
                    "usable": claude.eligible && g.usable_now,
                    "recommended": best.as_deref() == Some(g.id.as_str()),
                })).collect::<Vec<_>>()}))
            });
        }
        let one = match (provider, grant) {
            ("claude", Some(grant)) => Some(grant),
            ("claude", None) => Some(
                inventory
                    .claude
                    .as_ref()
                    .filter(|c| c.eligible)
                    .and_then(|c| c.grants.first())
                    .filter(|g| g.usable_now)
                    .map(|g| g.id.clone())
                    .ok_or(Failure::new("reset_refused"))?,
            ),
            _ if self.speak(|| {
                credits::inventory_line("codex", Some(&inventory), Utc::now()).can_use
            }) =>
            {
                None
            }
            _ => return Err(Failure::new("reset_refused")),
        };
        let shown = client
            .preview_reset_credit_grant(id, one.as_deref())
            .await
            .map_err(|e| reset_error(&e))?;
        use qb_proto::reset_credits::{ResetCreditExpiry, ResetCreditType};
        if !matches!(
            (provider, shown.grant.reset_type),
            ("codex", ResetCreditType::CodexRateLimits)
                | ("claude", ResetCreditType::ClaudeRateLimits)
        ) {
            return Err(Failure::new("preview_expired"));
        }
        self.speak(|| {
            let mut consent = locked(&self.resets);
            if !consent.ready(generation, shown.clone(), Utc::now()) {
                return Err(Failure::new("preview_expired"));
            }
            Ok(json!({"preview": {
                // This window's own number: the core's token stays here.
                "token": generation.to_string(),
                "account": id,
                "grant_id": shown.grant.id,
                "title": credits::claude_preview_title(&shown)
                    .unwrap_or_else(|| i18n::static_text("리셋권 1개 사용").into()),
                "body": credits::preview_body(&shown),
                "expires_at": match &shown.grant.expires_at {
                    ResetCreditExpiry::At { at } => Some(at.clone()),
                    _ => None,
                },
                "valid_until": shown.expires_at,
            }}))
        })
    }

    /// Spends exactly one credit, once, for the preview the user confirmed.
    async fn reset_use(&self, a: ops::ResetUse) -> Outcome<Value> {
        ops::agreed(Some(&a.phrase))?;
        let facts = self.refresh(false).await?;
        let row = account_row(&facts, &a.id)?;
        if self.speak(|| v2::reset_credit_account_refusal(&row.raw).is_some()) {
            return Err(Failure::new("reset_refused"));
        }
        let client = self.connected()?;
        let request = {
            let mut consent = locked(&self.resets);
            if consent.unknown.contains_key(&a.id) {
                return Err(Failure::new("reset_unknown"));
            }
            if consent.operation().to_string() != a.preview_token
                || consent.preview.as_ref().is_none_or(|p| p.account != a.id)
            {
                return Err(Failure::new("preview_expired"));
            }
            consent
                .confirm(&a.id, Utc::now())
                .ok_or(Failure::new("preview_expired"))?
        };
        let result = client.commit_reset_credit(&a.id, request).await;
        let (outcome, message, detail) = self.speak(|| {
            let mut consent = locked(&self.resets);
            consent.result(&a.id, &result);
            (
                result.as_ref().ok().map(|r| r.outcome),
                consent
                    .messages
                    .get(&a.id)
                    .map(|m| i18n::static_text(m).to_owned()),
                consent.result_detail.clone(),
            )
        });
        use qb_proto::reset_credit_action::ResetCreditOutcome::*;
        let mut reply = self
            .answer(json!({"result": {
                "outcome": outcome, "message": message, "detail": detail,
            }}))
            .await?;
        self.changed();
        let error = match (&result, outcome) {
            (_, Some(Reset | AlreadyRedeemed)) => return Ok(reply),
            (Err(ActionError::Stale), _) => "preview_expired",
            (_, Some(NothingToReset | NoCredit | Refused)) => "reset_refused",
            _ => "reset_unknown",
        };
        reply["ok"] = false.into();
        reply["error"] = error.into();
        Ok(reply)
    }

    async fn facts(&self) -> Outcome<Arc<Facts>> {
        let known = self.cache.lock().await.facts.clone();
        match known {
            Some(facts) => Ok(facts),
            None => self.refresh(false).await,
        }
    }

    /// Reads everything the page shows. Callers at the same moment share the
    /// order but each gets facts read after it asked.
    async fn refresh(&self, history: bool) -> Outcome<Arc<Facts>> {
        let mut cache = self.cache.lock().await;
        let client = self.connected()?;
        let want_history = (history || cache.history_at.is_some())
            && cache
                .history_at
                .is_none_or(|t| t.elapsed() >= HISTORY_EVERY);
        let home = self.home.clone();
        let (state, settings, sessions, auto, usage, keys) = tokio::join!(
            client.snapshot(),
            ops::live(&client),
            client.dashboard_sessions(Range::All),
            client.reset_automation(),
            async {
                if want_history {
                    client.dashboard_usage_history().await.ok()
                } else {
                    None
                }
            },
            tokio::task::spawn_blocking(move || PaidVault::new(&home).list_versioned().ok()),
        );
        let state = state.map_err(ops::read_error)?;
        let settings = settings?;
        let sessions = sessions.map_err(ops::read_error)?;
        let keys = keys.ok().flatten();
        let language = if settings.language == "en" {
            UiLanguage::En
        } else {
            UiLanguage::Ko
        };
        *locked(&self.language) = language;
        let guard = state.warnings.iter().rev().find_map(|w| match w {
            StateWarning::MoveBreaker {
                observed_at,
                until,
                forced,
                ..
            } if *until > Utc::now() => Some(view::MoveGuard {
                observed_at: *observed_at,
                until: *until,
                forced: *forced,
            }),
            _ => None,
        });
        let raw = serde_json::to_string(&state).map_err(|_| Failure::new("core_rejected"))?;
        let raw = locked(&self.resets).project_inventory(&raw);
        let (paid_revision, keys) = match keys {
            Some((revision, keys)) => (Some(revision), keys),
            None => (None, vec![]),
        };
        let accounts = i18n::with_language(language, || {
            v2::project_with_paid(&raw, SystemTime::now(), &keys)
        })
        .map_err(|_| Failure::new("core_rejected"))?;
        let mut snapshot = DashboardSnapshot::new(accounts);
        snapshot.sessions = sessions;
        snapshot.data_at = Some(Utc::now());
        snapshot.connection = Connection {
            core_ok: true,
            stream_ok: true,
            retry_seconds: 5,
        };
        match usage {
            Some(usage) => {
                snapshot.usage = usage;
                cache.history_at = Some(Instant::now());
            }
            None => {
                if let Some(old) = &cache.facts {
                    snapshot.usage = old.snapshot.usage.clone();
                }
            }
        }
        let facts = Arc::new(Facts {
            snapshot,
            settings: Arc::new(settings),
            auto: auto.ok().map(Arc::new),
            paid_revision,
            keys: Arc::new(keys),
            guard,
        });
        cache.facts = Some(facts.clone());
        Ok(facts)
    }

    /// Nothing but the saved look, for a window opened while the core is down.
    fn offline(&self) -> Facts {
        let config = qb_core::config::Config::load(&self.home).unwrap_or_default();
        let word = |v: Value| v.as_str().unwrap_or_default().to_owned();
        let accounts = v2::project("{\"accounts\":[]}", SystemTime::now())
            .expect("a fixed empty state projects");
        let vault = PaidVault::new(&self.home).list_versioned().ok();
        let (paid_revision, keys) = match vault {
            Some((revision, keys)) => (Some(revision), keys),
            None => (None, vec![]),
        };
        Facts {
            snapshot: DashboardSnapshot::new(accounts),
            settings: Arc::new(LiveSettings {
                revision: String::new(),
                theme: word(json!(config.tray.theme)),
                language: word(json!(config.ui.language)),
                limit_layout: word(json!(config.tray.limit_layout)),
                limit_text: word(json!(config.tray.limit_text)),
                private_names: config.tray.private_names,
                burst_new_sessions: 0,
                spread_threshold: 0,
                codex_reset_at: None,
                claude_reset_at: None,
                gate_weekly_pct: None,
                gate_weekly_pct_max: None,
                codex_speed: None,
                codex_pace: None,
                accounts: Default::default(),
                runtime: None,
            }),
            auto: None,
            paid_revision,
            keys: Arc::new(keys),
            guard: None,
        }
    }

    fn state(&self, facts: &Facts) -> Value {
        let unknown = locked(&self.resets).unknown.clone();
        self.speak(|| {
            view::state(&view::Inputs {
                snapshot: &facts.snapshot,
                clock: &Clock::local_now(),
                settings: &facts.settings,
                reset_auto: facts.auto.as_deref(),
                reset_unknown: &unknown,
                paid_revision: facts.paid_revision.as_deref(),
                keys: &facts.keys,
                move_guard: facts.guard.as_ref(),
            })
        })
    }
}

fn account_row<'a>(facts: &'a Facts, id: &str) -> Outcome<&'a v2::AccountRow> {
    crate::dashboard_model::account_rows(&facts.snapshot.accounts)
        .into_iter()
        .find(|r| r.paid.is_none() && r.raw.id == id)
        .ok_or(Failure::new("account_not_found"))
}

fn reset_error(error: &ActionError) -> Failure {
    match error {
        ActionError::Stale => Failure::new("preview_expired"),
        ActionError::Unknown => Failure::new("reset_unknown"),
        ActionError::Read(ClientError::Transport(e)) if e.is_connect() => {
            Failure::new("core_unavailable")
        }
        ActionError::Read(ClientError::Transport(_)) => Failure::new("timeout"),
        ActionError::Read(_) => Failure::new("reset_check_failed"),
    }
}

#[cfg(test)]
mod tests;
