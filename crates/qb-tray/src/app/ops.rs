//! Every change the page can ask for: a fixed list with typed arguments. The
//! checks are the ones of the former settings page (settings revision, account
//! existence, paid consent) and of the tray's reset and login flows.
use crate::client::{AccountAction, AccountPatch, AdminClient, ClientError, LoginStart, login};
use qb_core::paid::{PaidCaps, PaidError, PaidVault};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

/// A refusal the page can name. `unknown`: the request may have been carried
/// out, so it is never sent again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    /// A sentence from this program's own table, never the provider's.
    pub detail: Option<String>,
    pub unknown: bool,
}
impl Failure {
    pub const fn new(code: &'static str) -> Self {
        Self {
            code,
            detail: None,
            unknown: false,
        }
    }
    const fn unknown() -> Self {
        Self {
            code: "unknown_result",
            detail: None,
            unknown: true,
        }
    }
    pub fn json(&self) -> Value {
        json!({"ok": false, "error": self.code, "detail": self.detail, "unknown": self.unknown})
    }
}
pub type Outcome<T> = Result<T, Failure>;

/// Reading changes nothing, so a lost answer is simply an unreachable core.
pub(super) fn read_error(error: ClientError) -> Failure {
    Failure::new(match error {
        ClientError::Transport(e) if e.is_timeout() => "timeout",
        ClientError::Transport(_) => "core_unavailable",
        _ => "core_rejected",
    })
}

fn write_error(error: ClientError) -> Failure {
    match error {
        // Refused connections never delivered the request.
        ClientError::Transport(e) if e.is_connect() => Failure::new("core_unavailable"),
        ClientError::Transport(_) | ClientError::Decode(_) => Failure::unknown(),
        ClientError::Http(StatusCode::CONFLICT) => Failure::new("conflict"),
        ClientError::Http(StatusCode::TOO_MANY_REQUESTS) | ClientError::UsageWait(_) => {
            Failure::new("rate_limited")
        }
        error @ ClientError::AccountAction(_) => Failure {
            detail: Some(crate::client::short_error(&error).to_owned()),
            ..Failure::new("core_rejected")
        },
        _ => Failure::new("core_rejected"),
    }
}

fn paid_error(error: PaidError) -> Failure {
    use PaidError::*;
    Failure::new(match error {
        InvalidKey | UnsupportedKey => "invalid_key",
        InvalidLabel => "invalid_label",
        Duplicate(_) => "duplicate",
        OrganizationRequired | OrganizationChanged => "verify_first",
        InvalidCaps => "invalid_caps",
        Quarantined => "quarantined",
        NotQuarantined => "not_quarantined",
        RecoveryUncertain => "charge_uncertain",
        Pending => "pending",
        Verification(_) => "verification_failed",
        Stale => "conflict",
        ConsentRequired => "consent_required",
        NotFound => "key_not_found",
        Unavailable | InvalidState => "storage",
    })
}

fn consent(accepted: bool) -> Outcome<()> {
    if accepted {
        Ok(())
    } else {
        Err(Failure::new("consent_required"))
    }
}

/// An ID that is one URL path segment and nothing else.
pub(super) fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Debug, Deserialize)]
pub struct LiveSettings {
    pub revision: String,
    pub theme: String,
    pub language: String,
    /// Absent from an older core: the page shows the defaults.
    #[serde(default = "default_limit_layout")]
    pub limit_layout: String,
    #[serde(default = "default_limit_text")]
    pub limit_text: String,
    #[serde(default)]
    pub private_names: bool,
    pub burst_new_sessions: u32,
    pub spread_threshold: usize,
    pub codex_reset_at: Option<i64>,
    pub claude_reset_at: Option<i64>,
    pub gate_weekly_pct: Option<f64>,
    pub gate_weekly_pct_max: Option<f64>,
    pub codex_speed: Option<BTreeMap<String, qb_core::config::CodexSpeed>>,
    /// 이 필드가 없는 구판 코어에서는 전역 조절을 제공하지 않는다.
    pub codex_pace: Option<qb_core::config::CodexPace>,
    pub accounts: BTreeMap<String, AccountSettings>,
    pub runtime: Option<qb_core::settings_live::RuntimeSettings>,
}
fn default_limit_layout() -> String {
    "stacked".into()
}
fn default_limit_text() -> String {
    "inline".into()
}
#[derive(Debug, Deserialize)]
pub struct AccountSettings {
    pub quota_policy: Option<qb_core::config::QuotaPolicy>,
    pub spread_threshold: Option<usize>,
}

pub(super) async fn live(client: &AdminClient) -> Outcome<LiveSettings> {
    client.get("/admin/v1/settings").await.map_err(read_error)
}

/// The request as the page sends it. Arguments are decoded into their own type
/// in a second pass, so a pasted key is never copied into a generic value.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    op: String,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    paid_revision: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    args: Option<serde::de::IgnoredAny>,
}

pub struct Request {
    pub op: Op,
    pub revision: Option<String>,
    pub paid_revision: Option<String>,
}

macro_rules! args {
    ($($name:ident { $($(#[$meta:meta])* $field:ident : $type:ty),* $(,)? })*) => {$(
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$meta])* pub $field: $type),* }
    )*};
}
args! {
    None_ {}
    Activity { days: u8 }
    Consumption { range: Span }
    Id { id: String }
    Display { #[serde(default)] language: Option<String>, #[serde(default)] theme: Option<String> }
    TrayLimits { #[serde(default)] limit_layout: Option<String>, #[serde(default)] limit_text: Option<String> }
    Privacy { private_names: bool }
    Notifications { burst_new_sessions: u32 }
    Placement { #[serde(default)] codex_reset_at: Option<i64>, #[serde(default)] claude_reset_at: Option<i64>, #[serde(default)] spread_threshold: Option<usize>, #[serde(default)] gate_weekly_pct: Option<f64> }
    AccountSpread { id: String, spread_threshold: Option<usize> }
    AccountSpeed { id: String, speed: Option<qb_core::config::CodexSpeed> }
    Reserve { id: String, reserve_5h: u8, reserve_7d: u8, quota_policy: Option<qb_core::config::QuotaPolicy> }
    Account { id: String, operation: Operation, #[serde(default)] accept_paid: bool }
    Delete { id: String, confirm: bool }
    TrainingSet { id: String, allowed: bool, #[serde(default)] confirm: bool }
    ResetPreview { id: String, #[serde(default)] grant_id: Option<String> }
    ResetUse { id: String, preview_token: String, phrase: String }
    ResetAuto {
        action: AutoAction,
        #[serde(default)] id: Option<String>,
        #[serde(default)] binding: Option<String>,
        #[serde(default)] phrase: Option<String>,
        #[serde(default)] auto_revision: Option<u64>,
    }
    LoginBegin { provider: String, method: Method }
    KeyAdd {
        label: String,
        #[serde(deserialize_with = "secret")] secret: Zeroizing<String>,
        caps: PaidCaps,
        #[serde(default)] enable: bool,
        #[serde(default)] accept_paid: bool,
    }
    KeyCaps { id: String, caps: PaidCaps, #[serde(default)] accept_paid: bool }
    KeyRecover { id: String, acknowledge: bool }
    Urgent { id: String, action_id: String, on: bool }
    File { which: FileKind }
    Tray { which: TrayView }
    Ui { #[serde(default)] dirty: Option<bool>, #[serde(default)] close: bool }
}
fn secret<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(deserializer).map(Zeroizing::new)
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Pause,
    Resume,
    Enable,
    Disable,
    Drain,
    Undrain,
    CreditsOn,
    CreditsOff,
    RefreshUsage,
    RefreshToken,
    ReleaseHold,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutoAction {
    Enable,
    Disable,
    StopAll,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Browser,
    Device,
}
impl Method {
    fn core(self) -> login::LoginMethod {
        match self {
            Self::Browser => login::LoginMethod::Web,
            Self::Device => login::LoginMethod::Device,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Device => "device",
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum Span {
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    Week,
    #[serde(rename = "30d")]
    Month,
}
impl Span {
    pub fn name(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Config,
    Logs,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrayView {
    Takeover,
}

pub enum Op {
    Connect,
    Route,
    Read,
    History,
    Activity(Activity),
    Consumption(Consumption),
    Conversation(Id),
    Display(Display),
    TrayLimits(TrayLimits),
    Privacy(Privacy),
    Notifications(Notifications),
    Placement(Placement),
    AccountSpread(AccountSpread),
    AccountSpeed(AccountSpeed),
    CodexPace(qb_core::config::CodexPace),
    Reserve(Reserve),
    Account(Account),
    AccountDelete(Delete),
    Training(Id),
    TrainingSet(TrainingSet),
    ResetRefresh(Id),
    ResetPreview(ResetPreview),
    ResetUse(ResetUse),
    ResetAuto(ResetAuto),
    LoginStart(LoginBegin),
    LoginOpen(Id),
    LoginStatus(Id),
    LoginCancel(Id),
    KeyAdd(KeyAdd),
    KeyVerify(Id),
    KeyEnable(KeyCaps),
    KeyCaps(KeyCaps),
    KeyDisable(Id),
    KeysDisableAll,
    KeyRecover(KeyRecover),
    ConversationUrgent(Urgent),
    OpenFile(File),
    OpenTray(Tray),
    Ui(Ui),
}

pub fn decode(body: &[u8]) -> Outcome<Request> {
    fn args<T: DeserializeOwned>(body: &[u8]) -> Outcome<T> {
        #[derive(Deserialize)]
        struct Body<T> {
            args: T,
        }
        serde_json::from_slice::<Body<T>>(body)
            .map(|b| b.args)
            .map_err(|_| Failure::new("invalid"))
    }
    let head: Head = serde_json::from_slice(body).map_err(|_| Failure::new("invalid"))?;
    let bare = |op: Op| match &head.args {
        None => Ok(op),
        Some(_) => args::<None_>(body).map(|_| op),
    };
    let op = match head.op.as_str() {
        "connect" => bare(Op::Connect)?,
        "route" => bare(Op::Route)?,
        "read" => bare(Op::Read)?,
        "history" => bare(Op::History)?,
        "keys_disable_all" => bare(Op::KeysDisableAll)?,
        "activity" => Op::Activity(args(body)?),
        "consumption" => Op::Consumption(args(body)?),
        "conversation" => Op::Conversation(args(body)?),
        "display" => Op::Display(args(body)?),
        "tray_limits" => Op::TrayLimits(args(body)?),
        "privacy" => Op::Privacy(args(body)?),
        "notifications" => Op::Notifications(args(body)?),
        "placement" => Op::Placement(args(body)?),
        "account_spread" => Op::AccountSpread(args(body)?),
        "account_speed" => Op::AccountSpeed(args(body)?),
        "codex_pace" => Op::CodexPace(args(body)?),
        "reserve" => Op::Reserve(args(body)?),
        "account" => Op::Account(args(body)?),
        "account_delete" => Op::AccountDelete(args(body)?),
        "training" => Op::Training(args(body)?),
        "training_set" => Op::TrainingSet(args(body)?),
        "reset_refresh" => Op::ResetRefresh(args(body)?),
        "reset_preview" => Op::ResetPreview(args(body)?),
        "reset_use" => Op::ResetUse(args(body)?),
        "reset_auto" => Op::ResetAuto(args(body)?),
        "login_start" => Op::LoginStart(args(body)?),
        "login_open" => Op::LoginOpen(args(body)?),
        "login_status" => Op::LoginStatus(args(body)?),
        "login_cancel" => Op::LoginCancel(args(body)?),
        "key_add" => Op::KeyAdd(args(body)?),
        "key_verify" => Op::KeyVerify(args(body)?),
        "key_enable" => Op::KeyEnable(args(body)?),
        "key_caps" => Op::KeyCaps(args(body)?),
        "key_disable" => Op::KeyDisable(args(body)?),
        "key_recover" => Op::KeyRecover(args(body)?),
        "conversation_urgent" => Op::ConversationUrgent(args(body)?),
        "open_file" => Op::OpenFile(args(body)?),
        "open_tray" => Op::OpenTray(args(body)?),
        "ui" => Op::Ui(args(body)?),
        _ => return Err(Failure::new("invalid")),
    };
    Ok(Request {
        op,
        revision: head.revision,
        paid_revision: head.paid_revision,
    })
}

fn needed(revision: Option<&str>) -> Outcome<&str> {
    revision.ok_or(Failure::new("invalid"))
}

async fn patch(client: &AdminClient, path: &str, payload: Value) -> Outcome<()> {
    let response = client
        .request(reqwest::Method::PATCH, path)
        .json(&payload)
        .send()
        .await
        .map_err(|e| write_error(ClientError::Transport(e)))?;
    AdminClient::check_response(response)
        .await
        .map_err(write_error)?;
    Ok(())
}

/// Only the values the page sent: a missing one keeps what is saved.
async fn patch_settings(
    client: &AdminClient,
    revision: Option<&str>,
    values: &[(&str, Value)],
) -> Outcome<()> {
    let mut payload = serde_json::Map::new();
    for (name, value) in values {
        if !value.is_null() {
            payload.insert((*name).into(), value.clone());
        }
    }
    if payload.is_empty() {
        return Err(Failure::new("invalid"));
    }
    payload.insert("revision".into(), needed(revision)?.into());
    patch(client, "/admin/v1/settings", payload.into()).await
}

async fn account_exists(client: &AdminClient, id: &str) -> Outcome<()> {
    if !plain_id(id) {
        return Err(Failure::new("invalid"));
    }
    let snapshot = client.snapshot().await.map_err(read_error)?;
    if !snapshot.accounts.iter().any(|account| account.id == id) {
        return Err(Failure::new("account_not_found"));
    }
    Ok(())
}

async fn check_revision(client: &AdminClient, expected: &str) -> Outcome<()> {
    if live(client).await?.revision != expected {
        return Err(Failure::new("conflict"));
    }
    Ok(())
}

pub(super) async fn settings(client: &AdminClient, op: &Op, revision: Option<&str>) -> Outcome<()> {
    let values: Vec<(&str, Value)> = match op {
        Op::Display(a) => vec![("language", json!(a.language)), ("theme", json!(a.theme))],
        Op::TrayLimits(a) => vec![
            ("limit_layout", json!(a.limit_layout)),
            ("limit_text", json!(a.limit_text)),
        ],
        Op::Privacy(a) => vec![("private_names", json!(a.private_names))],
        Op::Notifications(a) => vec![("burst_new_sessions", json!(a.burst_new_sessions))],
        Op::Placement(a) => vec![
            ("spread_threshold", json!(a.spread_threshold)),
            ("codex_reset_at", json!(a.codex_reset_at)),
            ("claude_reset_at", json!(a.claude_reset_at)),
            ("gate_weekly_pct", json!(a.gate_weekly_pct)),
        ],
        Op::AccountSpeed(a) => {
            if !a.id.starts_with("cx-") {
                return Err(Failure::new("invalid"));
            }
            account_exists(client, &a.id).await?;
            vec![("codex_speed", json!({(a.id.as_str()): a.speed}))]
        }
        Op::CodexPace(pace) => {
            if !pace.accounts.is_empty() {
                // 현재 등록된 Codex 계정만 한 번 읽어 대조한다. 해제에는 계정이 필요 없다.
                let snapshot = client.snapshot().await.map_err(read_error)?;
                let known: std::collections::BTreeSet<_> = snapshot
                    .accounts
                    .iter()
                    .filter(|a| a.provider == qb_proto::admin_account::AdminProvider::Codex)
                    .map(|a| &a.id)
                    .collect();
                if !pace.accounts.iter().all(|id| known.contains(id)) {
                    return Err(Failure::new("account_not_found"));
                }
            }
            let mut value = json!(pace);
            if pace.use_reserve {
                if !live(client)
                    .await?
                    .runtime
                    .is_some_and(|r| r.pace_reserve_supported)
                {
                    return Err(Failure::new("invalid"));
                }
            } else {
                value.as_object_mut().unwrap().remove("use_reserve");
            }
            vec![("codex_pace", value)]
        }
        Op::AccountSpread(a) => {
            account_exists(client, &a.id).await?;
            vec![(
                "accounts",
                json!({(a.id.as_str()): {"spread_threshold": a.spread_threshold}}),
            )]
        }
        _ => return Err(Failure::new("invalid")),
    };
    patch_settings(client, revision, &values).await
}

pub(super) async fn reserve(
    client: &AdminClient,
    a: &Reserve,
    revision: Option<&str>,
) -> Outcome<()> {
    if a.reserve_5h > 100 || a.reserve_7d > 100 {
        return Err(Failure::new("invalid"));
    }
    let revision = needed(revision)?;
    account_exists(client, &a.id).await?;
    check_revision(client, revision).await?;
    let mut body = json!({"revision":revision,"reserve_5h":a.reserve_5h,"reserve_7d":a.reserve_7d});
    if let Some(policy) = a.quota_policy {
        body["quota_policy"] = json!(policy);
    }
    patch(client, &format!("/admin/v1/accounts/{}", a.id), body).await
}

/// Whether the provider may train on this account's conversations. Null: this
/// core cannot tell.
pub(super) async fn training(client: &AdminClient, a: &Id) -> Outcome<Value> {
    ask_training(client, &a.id, None).await
}

/// Allowing covers every conversation the account serves, so it needs a yes.
pub(super) async fn set_training(client: &AdminClient, a: &TrainingSet) -> Outcome<Value> {
    if a.allowed && !a.confirm {
        return Err(Failure::new("invalid"));
    }
    ask_training(client, &a.id, Some(a.allowed)).await
}

async fn ask_training(client: &AdminClient, id: &str, change: Option<bool>) -> Outcome<Value> {
    if !plain_id(id) {
        return Err(Failure::new("invalid"));
    }
    let path = format!("/admin/v1/accounts/{id}/training");
    let request = match change {
        None => client.request(reqwest::Method::GET, &path),
        Some(allowed) => client
            .request(reqwest::Method::POST, &path)
            .json(&json!({"allowed": allowed})),
    };
    let lost = |e| match change {
        None => read_error(ClientError::Transport(e)),
        Some(_) => write_error(ClientError::Transport(e)),
    };
    // The core asks the provider up to twice, and may renew the sign-in first.
    let response = request
        .timeout(std::time::Duration::from_secs(45))
        .send()
        .await
        .map_err(lost)?;
    Err(match response.status() {
        StatusCode::OK => return response.json().await.map_err(lost),
        StatusCode::METHOD_NOT_ALLOWED if change.is_none() => return Ok(Value::Null),
        StatusCode::NOT_FOUND => Failure::new("account_not_found"),
        StatusCode::UNPROCESSABLE_ENTITY => Failure::new("training_refused"),
        StatusCode::BAD_GATEWAY => Failure::unknown(),
        _ => Failure::new("training_unavailable"),
    })
}

pub(super) async fn account(
    client: &AdminClient,
    a: &Account,
    revision: Option<&str>,
) -> Outcome<()> {
    let id = a.id.as_str();
    if a.operation == Operation::CreditsOn {
        consent(a.accept_paid)?;
    }
    account_exists(client, id).await?;
    let guarded = |values: Value| async move {
        let mut values = values;
        values["revision"] = needed(revision)?.into();
        patch(client, &format!("/admin/v1/accounts/{id}"), values).await
    };
    let act = |action| async move {
        client
            .account_action(id, action)
            .await
            .map(|_| ())
            .map_err(write_error)
    };
    match a.operation {
        Operation::Enable | Operation::Disable => {
            check_revision(client, needed(revision)?).await?;
            act(if a.operation == Operation::Enable {
                AccountAction::Enable
            } else {
                AccountAction::Disable
            })
            .await
        }
        Operation::Drain => guarded(json!({"drain": true})).await,
        Operation::Undrain => guarded(json!({"drain": false})).await,
        Operation::CreditsOn => guarded(json!({"allow_credits": true})).await,
        // Turning spending off never fails on a stale page.
        Operation::CreditsOff => client
            .patch_account(
                id,
                AccountPatch {
                    allow_credits: Some(false),
                    ..Default::default()
                },
            )
            .await
            .map(|_| ())
            .map_err(write_error),
        Operation::Pause => act(AccountAction::Pause).await,
        Operation::Resume => act(AccountAction::Resume).await,
        Operation::RefreshUsage => act(AccountAction::RefreshUsage).await,
        Operation::ReleaseHold => act(AccountAction::ReleaseHold).await,
        Operation::RefreshToken => client.refresh_tokens(id).await.map_err(write_error),
    }
}

pub(super) async fn delete(client: &AdminClient, a: &Delete) -> Outcome<()> {
    consent(a.confirm)?;
    account_exists(client, &a.id).await?;
    client.delete_account(&a.id).await.map_err(write_error)
}

pub(super) async fn urgent(client: &AdminClient, a: &Urgent) -> Outcome<()> {
    client
        .set_session_urgent(&a.action_id, a.on)
        .await
        .map_err(write_error)
}

pub(super) async fn key(vault: &PaidVault, op: Op, revision: Option<&str>) -> Outcome<()> {
    match op {
        Op::KeyAdd(a) => {
            if !a.caps.valid(chrono::Utc::now().timestamp()) {
                return Err(Failure::new("invalid_caps"));
            }
            if a.enable {
                consent(a.accept_paid)?;
            }
            let (key, new_revision) = vault
                .register_with_caps(&a.secret, &a.label, a.caps, needed(revision)?)
                .map_err(paid_error)?;
            drop(a.secret);
            if a.enable {
                qb_core::paid::verify_and_enable(vault, &key.id, a.caps, &new_revision)
                    .await
                    .map_err(|_| Failure::new("key_registered_not_enabled"))?;
            }
            Ok(())
        }
        Op::KeyVerify(a) => qb_core::paid::verify(vault, &a.id)
            .await
            .map_err(paid_error),
        Op::KeyRecover(a) => {
            consent(a.acknowledge)?;
            qb_core::paid::recover(vault, &a.id, needed(revision)?)
                .await
                .map_err(paid_error)
        }
        Op::KeyEnable(a) => {
            consent(a.accept_paid)?;
            vault
                .enable_checked(&a.id, a.caps, needed(revision)?)
                .map_err(paid_error)
        }
        Op::KeyCaps(a) => vault
            .edit_caps(&a.id, a.caps, needed(revision)?, a.accept_paid)
            .map_err(paid_error),
        Op::KeyDisable(a) => vault.disable(Some(&a.id)).map_err(paid_error),
        Op::KeysDisableAll => vault.disable(None).map_err(paid_error),
        _ => Err(Failure::new("invalid")),
    }
}

/// The exact words both languages accept, as in the tray's own dialogs.
pub(super) fn agreed(phrase: Option<&str>) -> Outcome<()> {
    if matches!(phrase, Some("동의합니다" | "I agree")) {
        Ok(())
    } else {
        Err(Failure::new("phrase"))
    }
}

pub(super) async fn reset_auto(client: &AdminClient, a: &ResetAuto) -> Outcome<()> {
    use qb_proto::reset_automation::{Action, Change};
    let account = || {
        a.id.clone()
            .filter(|id| plain_id(id))
            .ok_or(Failure::new("invalid"))
    };
    let (revision, action) = match a.action {
        AutoAction::Enable => {
            agreed(a.phrase.as_deref())?;
            (
                a.auto_revision,
                Action::Enable {
                    account: account()?,
                    binding: a.binding.clone().ok_or(Failure::new("invalid"))?,
                    consent: a.phrase.clone().unwrap_or_default(),
                },
            )
        }
        AutoAction::Disable => (
            a.auto_revision,
            Action::Disable {
                account: account()?,
            },
        ),
        AutoAction::StopAll => (None, Action::StopAll),
    };
    // Stopping never depends on what the page last saw.
    let revision = match (a.action, revision) {
        (AutoAction::Enable, revision) => revision.ok_or(Failure::new("invalid"))?,
        _ => {
            client
                .reset_automation()
                .await
                .map_err(read_error)?
                .revision
        }
    };
    client
        .change_reset_automation(&Change { revision, action })
        .await
        .map(|_| ())
        .map_err(write_error)
}

/// The one sign-in this window started. Its address stays here: the page can
/// ask to open it, never supply one.
#[derive(Clone, Debug)]
pub(super) struct Login {
    pub id: String,
    provider: String,
    method: Method,
    url: String,
    code: Option<String>,
    expires_at: chrono::DateTime<chrono::Utc>,
    pub status: &'static str,
    account: Option<String>,
    reason: Option<String>,
}
impl Login {
    fn new(provider: String, method: Method, start: LoginStart) -> Self {
        // A browser sign-in lives ten minutes in the core.
        let seconds = start.device.as_ref().map_or(600, |d| d.expires_in);
        Self {
            id: start.login_id,
            provider,
            method,
            url: start.auth_url,
            code: start.device.map(|d| d.user_code),
            expires_at: chrono::Utc::now()
                + chrono::Duration::seconds(i64::try_from(seconds).unwrap_or(600)),
            status: "pending",
            account: None,
            reason: None,
        }
    }
    pub fn openable(&self) -> Option<&str> {
        (self.status == "pending"
            && login::trusted_url(&self.provider, self.method.core(), &self.url))
        .then_some(self.url.as_str())
    }
    pub fn json(&self) -> Value {
        json!({
            "id": self.id, "provider": self.provider, "method": self.method.name(),
            "url": self.url, "code": self.code,
            "expires_at": self.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "status": self.status, "account": self.account, "reason": self.reason,
        })
    }
}

pub(super) async fn login_start(client: &AdminClient, a: LoginBegin) -> Outcome<Login> {
    if !matches!(
        (a.provider.as_str(), a.method),
        ("claude" | "codex", Method::Browser) | ("codex", Method::Device)
    ) {
        return Err(Failure::new("invalid"));
    }
    match client
        .start_login_with_method(&a.provider, a.method.core())
        .await
    {
        Ok(start) => Ok(Login::new(a.provider, a.method, start)),
        Err(error) => {
            // A reply that could not be used still names a session: end it.
            if let Some(id) = login::known_session(&error) {
                let _ = client.cancel_login(id).await;
            }
            Err(match login::start_error(&error) {
                login::LoginFailure::Busy => Failure::new("login_busy"),
                login::LoginFailure::RateLimited => Failure::new("rate_limited"),
                login::LoginFailure::Unavailable => Failure::new("login_failed"),
                login::LoginFailure::Unknown if error.core_absent() => {
                    Failure::new("core_unavailable")
                }
                login::LoginFailure::Unknown => Failure::new("login_unknown"),
            })
        }
    }
}

pub(super) async fn login_status(client: &AdminClient, login: &mut Login) -> Outcome<()> {
    if login.status != "pending" {
        return Ok(());
    }
    match client.login_status(&login.id).await {
        Ok(now) => {
            login.status = now.status.as_str();
            login.account = now.account_id.filter(|id| plain_id(id));
            login.reason = super::view::code(now.error.as_deref()).map(str::to_owned);
            Ok(())
        }
        // The core forgets a finished sign-in after ten minutes.
        Err(ClientError::Http(StatusCode::NOT_FOUND)) => {
            login.status = "expired";
            Ok(())
        }
        Err(error) => Err(read_error(error)),
    }
}

pub(super) async fn login_cancel(client: &AdminClient, login: &mut Login) -> Outcome<()> {
    if login.status != "pending" {
        return Ok(());
    }
    match client.cancel_login(&login.id).await {
        Ok(()) => {
            login.status = "cancelled";
            Ok(())
        }
        // It may have finished a moment earlier: the core knows.
        Err(_) => login_status(client, login).await,
    }
}
