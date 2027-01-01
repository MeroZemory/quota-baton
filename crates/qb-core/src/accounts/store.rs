use super::{Account, Health, Tokens, crypto, lease::Lease};
mod selection;
#[cfg(any(windows, feature = "testkit"))]
#[path = "store/takeover_source.rs"]
mod takeover_source;
// The existing Linux unit test checks the pure writer's pre-mutation guard.
#[cfg(any(windows, feature = "testkit", test))]
#[path = "store/takeover_publication.rs"]
mod takeover_publication;
use crate::config::{CodexPace, CodexSpeed, CodexSpeedMode};
pub(crate) use selection::StoreUnavailableEvidence;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("credential lease is already held")]
    LeaseBusy,
    #[error("credential lease is unavailable")]
    LeaseUnavailable,
    #[error("account storage I/O failed")]
    Io,
    #[error("account storage permissions are unsafe")]
    StoragePermission(#[source] std::io::Error),
    #[error("invalid account data")]
    InvalidData,
    #[error("account secret protection failed")]
    Crypto,
    #[error("account was not found")]
    NotFound,
    #[error("account generation conflict (expected {expected:?}, actual {actual:?})")]
    GenerationConflict {
        expected: Option<u64>,
        actual: Option<u64>,
    },
    #[error("account identity hash collision")]
    IdentityCollision,
    #[error("account token metadata is older than stored metadata")]
    OlderToken,
    #[error("credential save requires an ordinary native health transition")]
    CredentialHealthChange,
    #[error("account store synchronization failed")]
    Synchronization,
    #[error("settings changed; reload and try again")]
    SettingsConflict,
}

/// Why `DELETE /accounts/{id}` did not remove an account (R33).
#[derive(Debug, thiserror::Error)]
pub enum DeleteError {
    /// Unknown or malformed id; nothing was changed.
    #[error("account was not found")]
    NotFound,
    /// Stopped writes, or a login migration or fenced takeover owns the id.
    #[error("account is busy")]
    Busy,
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[derive(Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    account: Account,
    secret_dpapi_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    takeover_receipt: Option<super::takeover::Receipt>,
}

#[derive(Default)]
struct CodexSpeedSettings {
    manual: BTreeMap<String, CodexSpeed>,
    pace: CodexPace,
    // 직전 전송 허가 검사에서 읽은 대상 계정의 메타데이터만 보관한다. 인증 토큰은 포함되지 않는다.
    admitted: BTreeMap<String, (u64, Account)>,
    // 이미 승인되어 쓰기 대기 중인 요청은 계획이 해제된 뒤에도 기존 예약 기준으로 재검사한다.
    // 이 코어에서 예약분 포함 대상이었던 계정만 보관한다. 인증 정보는 담지 않는다.
    reserve_recheck: BTreeMap<String, Account>,
}

impl CodexSpeedSettings {
    fn manual_tier(&self, id: &str, now: i64) -> Option<&'static str> {
        let speed = self.manual.get(id)?;
        (now < speed.until).then_some(match speed.mode {
            CodexSpeedMode::Fast => "priority",
            CodexSpeedMode::Standard => "default",
        })
    }

    fn active_pace(&self, now: i64) -> CodexPace {
        if now < self.pace.until {
            self.pace.clone()
        } else {
            CodexPace::default()
        }
    }
}

pub struct AccountStore {
    dir: PathBuf,
    protector: crypto::SecretProtector,
    gate: Mutex<()>,
    observer: Mutex<Option<AccountObserver>>,
    plan_observer: Mutex<Option<PlanObserver>>,
    pre_mutation: Mutex<Option<PreMutationHook>>,
    selection: Arc<selection::SelectionOwner>,
    lease: Mutex<Option<Lease>>,
    policies: Mutex<std::collections::BTreeMap<String, crate::config::QuotaPolicy>>,
    codex_speed: Mutex<CodexSpeedSettings>,
    pace_revision: AtomicU64,
    writes_stopped: AtomicBool,
}

pub type AccountObserver = Arc<dyn Fn(&Account, &Health) + Send + Sync>;
pub(crate) type PlanObserver = Arc<dyn Fn(&Account, Option<&str>) + Send + Sync>;

/// Internal revocation notification, never permission to publish a proof.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MetadataMutation {
    Ordinary,
    Release,
    QuotaRejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BeforeAccountMutation<'a> {
    Metadata {
        id: &'a str,
        cause: MetadataMutation,
    },
    HealthExpiry {
        id: &'a str,
    },
    Settings {
        id: &'a str,
    },
    FullSave {
        id: &'a str,
    },
    /// A restricted save ATTEMPT, not a continuity certificate or success event.
    /// Current proof invalidation is identical to FullSave, before any read.
    CredentialSave {
        id: &'a str,
        expected_generation: u64,
        refresh_uncertain: bool,
    },
    Retire {
        id: &'a str,
    },
    Stop,
}

/// The runtime adapter owns an Option<AcceptPermit> plus a weak proof owner.
/// Consume/replace only that permit through its own invalidation; failure must
/// leave it empty. No store access, I/O, awaits, panics, or retained references.
/// This callback conveys no success authority to the store.
pub(crate) trait ReportMutation {
    fn before_store_mutation(&mut self, id: &str);
}

pub(crate) enum MetadataCause<'a> {
    Mutation(MetadataMutation),
    UsageReport(&'a mut dyn ReportMutation),
}

pub(crate) type PreMutationHook = Arc<dyn for<'a> Fn(BeforeAccountMutation<'a>) + Send + Sync>;

impl AccountStore {
    pub fn home(&self) -> &Path {
        self.dir.parent().expect("account store has a home")
    }

    /// 전송 직전에는 계정 파일을 읽거나 트랜잭션을 기다릴 수 없다.
    /// 처리 중인 변경의 결과가 불확실하면 이번 요청의 자동 조절을 건너뛴다.
    pub(crate) fn pace_revision(&self) -> Option<u64> {
        let _guard = self.gate.try_lock().ok()?;
        (!self.writes_stopped()).then(|| self.pace_revision.load(Ordering::Acquire))
    }

    fn invalidate_pace(&self) {
        self.pace_revision.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn initialize_codex_speed(&self, speeds: &BTreeMap<String, CodexSpeed>) {
        let mut settings = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
        self.invalidate_pace();
        settings.manual.clone_from(speeds);
    }

    pub(crate) fn initialize_codex_pace(&self, pace: &CodexPace) {
        let mut settings = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
        self.invalidate_pace();
        settings.admitted.clear();
        settings.pace.clone_from(pace);
    }

    pub(crate) fn codex_pace(&self) -> CodexPace {
        self.codex_speed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_pace(chrono::Utc::now().timestamp())
    }

    /// 같은 PATCH의 수동 고정과 전역 정책을 한 번에 읽고 전송 시각으로 만료를 판정한다.
    pub(crate) fn codex_tier_and_pace(
        &self,
        id: &str,
        now: i64,
    ) -> (Option<&'static str>, CodexPace) {
        let speeds = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
        let plan = speeds.active_pace(now);
        if let Some(tier) = speeds.manual_tier(id, now)
            && (plan.account_first || !plan.accounts.iter().any(|key| key == id))
        {
            return (Some(tier), CodexPace::default());
        }
        (None, plan)
    }

    pub(crate) fn codex_tier(&self, id: &str, now: i64) -> Option<&'static str> {
        self.codex_tier_and_pace(id, now).0
    }

    pub(crate) fn fixed_tier(&self, id: &str, now: i64) -> Option<&'static str> {
        self.codex_speed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .manual_tier(id, now)
    }

    pub(crate) fn active_codex_speed(&self, now: i64) -> BTreeMap<String, CodexSpeed> {
        self.codex_speed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .manual
            .iter()
            .filter(|(_, speed)| now < speed.until)
            .map(|(id, speed)| (id.clone(), *speed))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn set_codex_speed_for_test(&self, id: &str, mode: &str, until: i64) {
        let speeds = &mut self.codex_speed.lock().unwrap().manual;
        self.invalidate_pace();
        let mode = match mode {
            "fast" => CodexSpeedMode::Fast,
            "standard" => CodexSpeedMode::Standard,
            "clear" => {
                speeds.remove(id);
                return;
            }
            _ => panic!("invalid speed mode"),
        };
        speeds.insert(id.into(), CodexSpeed { mode, until });
    }

    pub(crate) fn set_quota_policy(&self, id: &str, policy: crate::config::QuotaPolicy) {
        let mut policies = self.policies.lock().unwrap_or_else(|e| e.into_inner());
        self.invalidate_pace();
        policies.insert(id.into(), policy);
    }

    pub(crate) fn flexible_accounts(&self) -> Vec<String> {
        self.policies
            .lock()
            .map(|policies| {
                policies
                    .iter()
                    .filter(|(_, p)| p.soft_5h || p.soft_7d)
                    .map(|(id, _)| id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn quota_policy(&self, id: &str) -> crate::config::QuotaPolicy {
        self.policies
            .lock()
            .ok()
            .and_then(|m| m.get(id).copied())
            .unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    fn write_settings_unlocked(
        &self,
        account: &Account,
        drain: Option<bool>,
        allow_credits: Option<bool>,
        reserve_5h: Option<u8>,
        reserve_7d: Option<u8>,
        policy: Option<crate::config::QuotaPolicy>,
        previous: Option<&str>,
    ) -> Result<String, StoreError> {
        let id = &account.id;
        self.path(id)?;
        let path = self.home().join("config.toml");
        let mut value: toml_edit::DocumentMut = previous
            .unwrap_or_default()
            .parse()
            .map_err(|_| StoreError::InvalidData)?;
        let accounts = value
            .entry("accounts")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .ok_or(StoreError::InvalidData)?;
        let new_section = !accounts.contains_key(id);
        let settings = accounts
            .entry(id)
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .ok_or(StoreError::InvalidData)?;
        if let Some(p) = policy {
            let mut v = toml_edit::InlineTable::new();
            v.insert("soft_5h", p.soft_5h.into());
            v.insert("soft_7d", p.soft_7d.into());
            v.insert("boost_expiry", p.boost_expiry.into());
            v.insert("boost_existing", p.boost_existing.into());
            v.insert("boost_until", p.boost_until.into());
            settings.insert("quota_policy", toml_edit::value(v));
        }
        // A new TOML section activates defaults for all other account settings
        // on startup. Persist pre-existing metadata for the unspecified fields.
        let drain = drain.or_else(|| (new_section && account.drain).then_some(true));
        let allow_credits =
            allow_credits.or_else(|| (new_section && account.allow_credits).then_some(true));
        let reserve_5h = reserve_5h
            .or_else(|| (new_section && account.reserve_5h != 0).then_some(account.reserve_5h));
        let reserve_7d = reserve_7d
            .or_else(|| (new_section && account.reserve_7d != 0).then_some(account.reserve_7d));
        for (key, flag) in [("drain", drain), ("allow_credits", allow_credits)] {
            if let Some(flag) = flag {
                let decor = settings
                    .get(key)
                    .and_then(toml_edit::Item::as_value)
                    .map(|v| v.decor().clone())
                    .unwrap_or_default();
                let mut replacement = toml_edit::Value::from(flag);
                *replacement.decor_mut() = decor;
                settings.insert(key, toml_edit::Item::Value(replacement));
            }
        }
        for (key, reserve) in [("reserve_5h", reserve_5h), ("reserve_7d", reserve_7d)] {
            if let Some(reserve) = reserve {
                let decor = settings
                    .get(key)
                    .and_then(toml_edit::Item::as_value)
                    .map(|v| v.decor().clone())
                    .unwrap_or_default();
                let mut replacement = toml_edit::Value::from(i64::from(reserve));
                *replacement.decor_mut() = decor;
                settings.insert(key, toml_edit::Item::Value(replacement));
            }
        }
        let bytes = value.to_string();
        crate::config::Config::parse_text(&bytes).map_err(|_| StoreError::InvalidData)?;
        if crate::settings_live::checked_read(self.home())
            .map_err(|_| StoreError::Io)?
            .as_deref()
            != previous
        {
            return Err(StoreError::SettingsConflict);
        }
        self.atomic_write(&path, bytes.as_bytes())?;
        Ok(bytes)
    }

    /// Caller holds the store transaction across reading, persistence and the
    /// infallible live-setting callback. Other config writers share this gate.
    pub(crate) fn live_settings(
        &self,
        patch: Option<&crate::settings_live::SettingsPatch>,
        apply: impl FnOnce(&mut crate::settings_live::SettingsSnapshot),
    ) -> Result<crate::settings_live::SettingsSnapshot, crate::settings_live::SettingsError> {
        use crate::settings_live::{self, SettingsError};
        let _guard = self.transaction()?;
        if self.writes_stopped() {
            return Err(SettingsError::Unavailable);
        }
        let accounts = Self::read_metadata_dir(&self.dir)?;
        let ids = accounts
            .iter()
            .map(|account| account.id.clone())
            .collect::<Vec<_>>();
        let account_defaults = accounts
            .iter()
            .map(|account| {
                (
                    account.id.clone(),
                    crate::config::AccountConfig {
                        drain: account.drain,
                        allow_credits: account.allow_credits,
                        reserve_5h: account.reserve_5h,
                        reserve_7d: account.reserve_7d,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let (original, mut snapshot) = settings_live::read_snapshot(self.home(), &ids)?;
        if let Some(patch) = patch {
            let (updated, result) = settings_live::prepare_edit(
                original.as_deref(),
                snapshot,
                patch,
                &account_defaults,
            )?;
            if settings_live::checked_read(self.home())? != original {
                return Err(SettingsError::Conflict);
            }
            snapshot = result;
            if original.as_deref().unwrap_or_default() != updated {
                self.atomic_write(&self.home().join("config.toml"), updated.as_bytes())?;
            } else {
                // 디스크와 같은 정책을 다시 적용해도 실행 중인 값은 바뀔 수 있다.
                self.invalidate_pace();
                snapshot.revision = settings_live::revision(original.as_deref());
            }
            // 이번에 저장한 항목만 바꾼다. 다른 항목의 외부 편집은 재시작 전까지 반영하지 않는다.
            if !patch.codex_speed.is_empty() || patch.codex_pace.is_some() {
                let mut speeds = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
                for (id, change) in &patch.codex_speed {
                    if let Some(speed) = change {
                        speeds.manual.insert(id.clone(), *speed);
                    } else {
                        speeds.manual.remove(id);
                    }
                }
                if let Some(pace) = &patch.codex_pace {
                    speeds.pace.clone_from(pace);
                    if pace.use_reserve {
                        for account in &accounts {
                            if pace.accounts.contains(&account.id) {
                                speeds
                                    .reserve_recheck
                                    .insert(account.id.clone(), account.clone());
                            }
                        }
                    }
                }
                // 속도 변경 직전에 같은 트랜잭션에서 읽은 계정 정보만 사용한다.
                // 대기 중인 WebSocket의 전송 허가 뒤에는 디스크를 읽지 않는다.
                let revision = self.pace_revision.load(Ordering::Acquire);
                speeds.admitted = accounts
                    .into_iter()
                    .filter(|a| speeds.pace.accounts.contains(&a.id))
                    .map(|a| (a.id.clone(), (revision, a)))
                    .collect();
            }
        }
        apply(&mut snapshot);
        Ok(snapshot)
    }
    // 조회와 미리보기는 실행 중인 코어의 lease를 빼앗지 않는다.
    pub fn list_metadata(home: &Path) -> Result<Vec<Account>, StoreError> {
        let mut accounts = Self::read_metadata_dir(&home.join("accounts"))?;
        for account in &mut accounts {
            account.expire_health(chrono::Utc::now());
        }
        Ok(accounts)
    }
    pub fn acquire(home: &Path) -> Result<Self, StoreError> {
        let dir = crate::platform::prepare_account_directory(home)?;
        let lease = Lease::acquire(&dir)?;
        let protector = crypto::account_secret_protector(home)?;
        let store = Self {
            dir,
            protector,
            gate: Mutex::new(()),
            observer: Mutex::new(None),
            plan_observer: Mutex::new(None),
            pre_mutation: Mutex::new(None),
            selection: Arc::new(selection::SelectionOwner::default()),
            lease: Mutex::new(Some(lease)),
            policies: Mutex::new(Default::default()),
            codex_speed: Mutex::new(Default::default()),
            pace_revision: AtomicU64::new(0),
            writes_stopped: AtomicBool::new(false),
        };
        // Validate durable fences before any runtime job can read credentials.
        // Recovery never touches the native source or presents a token.
        store.recover_takeovers()?;
        store.recover_login_migration()?;
        Ok(store)
    }

    /// Keep the managed service lease through runtime and writer shutdown.
    pub(crate) fn retain_service_lease(&self) -> anyhow::Result<()> {
        let guard = self
            .lease
            .lock()
            .map_err(|_| anyhow::anyhow!("service lease unavailable"))?;
        guard
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("service lease unavailable"))?
            .retain_for_service()
    }

    /// Release the home lease while read-only runtime objects are still
    /// alive. Takeover uses this after all writers and refresh tasks stop;
    /// ordinary shutdown still releases it through Drop.
    pub fn release_lease(&self) {
        self.stop_writes();
        let lease = self
            .lease
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        drop(lease);
    }

    /// Serialize the final write boundary with all account transactions.
    pub fn stop_writes(&self) {
        let _guard = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        self.before_mutation(BeforeAccountMutation::Stop);
        self.writes_stopped.store(true, Ordering::Release);
    }

    pub fn writes_stopped(&self) -> bool {
        self.writes_stopped.load(Ordering::Acquire)
    }

    /// Called after each successful account write, under the transaction gate.
    /// Observers must not query the store, perform I/O, or panic.
    pub fn set_observer(&self, observer: AccountObserver) {
        *self
            .observer
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(observer);
    }

    /// Credential-derived plan changes only; usage retains its committed hook.
    pub(crate) fn set_plan_observer(&self, observer: PlanObserver) {
        *self.plan_observer.lock().unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    /// Caller holds transaction(), before any runtime producer is published.
    /// Capture only Weak proof-owner state; replacing a live hook is unsupported.
    pub(crate) fn set_pre_mutation_hook_unlocked(&self, hook: PreMutationHook) {
        *self
            .pre_mutation
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(hook);
    }

    fn before_mutation(&self, mutation: BeforeAccountMutation<'_>) {
        // Bound identifiers without moving any native error/return boundary.
        let id = match mutation {
            BeforeAccountMutation::Metadata { id, .. }
            | BeforeAccountMutation::HealthExpiry { id }
            | BeforeAccountMutation::Settings { id }
            | BeforeAccountMutation::FullSave { id }
            | BeforeAccountMutation::CredentialSave { id, .. }
            | BeforeAccountMutation::Retire { id } => Some(id),
            BeforeAccountMutation::Stop => None,
        };
        if id.is_some_and(|id| self.path(id).is_err()) {
            return;
        }
        // 계정 삭제와 인수는 파일 교체를 거치지 않는 경로도 있다.
        if matches!(mutation, BeforeAccountMutation::Retire { .. }) {
            self.invalidate_pace();
        }
        self.selection.revoke(id);
        let hook = self
            .pre_mutation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        // The registration lock is released before invoking a leaf callback.
        if let Some(hook) = hook {
            hook(mutation);
        }
    }

    fn notify(&self, account: &Account, previous: &Health) {
        let observer = self
            .observer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(observer) = observer {
            observer(account, previous);
        }
    }

    pub(crate) fn transaction(&self) -> Result<MutexGuard<'_, ()>, StoreError> {
        self.gate.lock().map_err(|_| StoreError::Synchronization)
    }

    pub fn list(&self) -> Result<Vec<Account>, StoreError> {
        let _guard = self.transaction()?;
        self.list_unlocked()
    }

    pub(crate) fn list_unlocked(&self) -> Result<Vec<Account>, StoreError> {
        Self::read_metadata_dir(&self.dir)?
            .into_iter()
            .map(|account| self.load_unlocked(&account.id))
            .collect()
    }

    fn read_metadata_dir(dir: &Path) -> Result<Vec<Account>, StoreError> {
        let mut accounts = Vec::new();
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(accounts),
            Err(_) => return Err(StoreError::Io),
        };
        for entry in entries {
            let path = entry.map_err(|_| StoreError::Io)?.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                let record = Self::read_path(&path)?;
                if path.file_stem().and_then(|s| s.to_str()) != Some(&record.account.id) {
                    return Err(StoreError::InvalidData);
                }
                accounts.push(record.account);
            }
        }
        accounts.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(accounts)
    }

    pub fn load(&self, id: &str) -> Result<Account, StoreError> {
        let _guard = self.transaction()?;
        let account = self.load_unlocked(id)?;
        let mut speeds = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
        if chrono::Utc::now().timestamp() < speeds.pace.until
            && speeds.pace.accounts.iter().any(|key| key == id)
        {
            speeds.admitted.insert(
                id.to_owned(),
                (self.pace_revision.load(Ordering::Acquire), account.clone()),
            );
        }
        Ok(account)
    }

    pub(crate) fn reserve_recheck_account(&self, id: &str) -> Option<Account> {
        self.codex_speed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve_recheck
            .get(id)
            .cloned()
    }

    fn remember_reserve_account(&self, account: &Account) {
        let mut speeds = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(current) = speeds.reserve_recheck.get_mut(&account.id) {
            current.clone_from(account);
        }
    }

    pub(crate) fn pace_account(&self, id: &str, revision: u64) -> Option<Account> {
        let speeds = self.codex_speed.try_lock().ok()?;
        let (current, account) = speeds.admitted.get(id)?;
        (*current == revision).then(|| account.clone())
    }

    // Caller holds transaction(); adoption validates before any expiry mutation.
    pub(crate) fn read_account_unlocked(&self, id: &str) -> Result<Account, StoreError> {
        Ok(self.read(id)?.account)
    }

    /// Caller holds transaction() through exact captured-hold validation, this
    /// native expiry, and fresh eligibility checks. This never acquires the gate.
    /// Unlike ordinary load, stopped writes cannot return an unexpired account
    /// as a successful expiry inspection. No result here grants resume authority.
    pub(crate) fn expire_health_unlocked(&self, id: &str) -> Result<Account, StoreError> {
        if self.writes_stopped() {
            return Err(StoreError::LeaseUnavailable);
        }
        // Reuse the native id-only HealthExpiry hook, generation fence, durable
        // metadata write and post-observer. Any failed persistence returns Err.
        self.load_unlocked(id)
    }

    fn load_unlocked(&self, id: &str) -> Result<Account, StoreError> {
        let mut record = self.read(id)?;
        if !self.writes_stopped() && record.account.expire_health(chrono::Utc::now()) {
            self.before_mutation(BeforeAccountMutation::HealthExpiry { id });
            let generation = record.account.generation;
            self.write_metadata_record(record, generation)
        } else {
            Ok(record.account)
        }
    }

    /// Mutates current metadata while holding the credential lease and transaction.
    /// No token decryption is performed. Async callers must use spawn_blocking.
    pub fn update_metadata(
        &self,
        id: &str,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        let _guard = self.transaction()?;
        self.update_metadata_unlocked(id, update)
    }

    /// Compare the failed access token under the metadata transaction. Metadata
    /// generations may advance while a refresh is in flight without rotating it.
    pub fn update_metadata_for_token(
        &self,
        id: &str,
        failed: &str,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        let _guard = self.transaction()?;
        self.before_mutation(BeforeAccountMutation::Metadata {
            id,
            cause: MetadataMutation::Ordinary,
        });
        // Expire even when a stale token suppresses the requested transition.
        self.load_unlocked(id)?;
        let record = self.read(id)?;
        let tokens = self
            .protector
            .decrypt(&record.account.id, &record.secret_dpapi_b64)?;
        if tokens.access_token != failed {
            return Ok(record.account);
        }
        self.update_metadata_unlocked(id, update)
    }

    pub fn update_settings(
        &self,
        id: &str,
        drain: Option<bool>,
        allow_credits: Option<bool>,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        self.update_reserve_settings(id, drain, allow_credits, None, None, update)
    }

    pub fn update_reserve_settings(
        &self,
        id: &str,
        drain: Option<bool>,
        allow_credits: Option<bool>,
        reserve_5h: Option<u8>,
        reserve_7d: Option<u8>,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        self.update_reserve_settings_revision(
            id,
            drain,
            allow_credits,
            reserve_5h,
            reserve_7d,
            None,
            None,
            update,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_reserve_settings_revision(
        &self,
        id: &str,
        drain: Option<bool>,
        allow_credits: Option<bool>,
        reserve_5h: Option<u8>,
        reserve_7d: Option<u8>,
        policy: Option<crate::config::QuotaPolicy>,
        expected_revision: Option<&str>,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        if reserve_5h.is_some_and(|v| v > 100) || reserve_7d.is_some_and(|v| v > 100) {
            return Err(StoreError::InvalidData);
        }
        let _guard = self.transaction()?;
        if policy.is_some_and(|p| {
            expected_revision.is_none()
                || reserve_5h.is_none()
                || reserve_7d.is_none()
                || p.boost_until < 0
                || (p.boost_expiry && p.boost_until != 0)
                || p.boost_until > chrono::Utc::now().timestamp() + 366 * 86400
        }) {
            return Err(StoreError::InvalidData);
        }
        let checked = if let Some(expected) = expected_revision {
            let previous =
                crate::settings_live::checked_read(self.home()).map_err(|_| StoreError::Io)?;
            if crate::settings_live::revision(previous.as_deref()) != expected {
                return Err(StoreError::SettingsConflict);
            }
            Some(previous)
        } else {
            None
        };
        self.before_mutation(BeforeAccountMutation::Settings { id });
        let account = self.read(id)?.account;
        if self.writes_stopped() {
            return Err(StoreError::LeaseUnavailable);
        }
        if drain.is_some()
            || allow_credits.is_some()
            || reserve_5h.is_some()
            || reserve_7d.is_some()
        {
            // Startup applies config over metadata. A refused metadata edit must
            // therefore restore the exact previous config, including comments.
            let previous = match checked {
                Some(previous) => previous,
                None => {
                    crate::settings_live::checked_read(self.home()).map_err(|_| StoreError::Io)?
                }
            };
            let written = self.write_settings_unlocked(
                &account,
                drain,
                allow_credits,
                reserve_5h,
                reserve_7d,
                policy,
                previous.as_deref(),
            )?;
            return match self.update_metadata_unlocked(id, update) {
                Ok(account) => {
                    if let Some(p) = policy {
                        self.set_quota_policy(id, p);
                    }
                    Ok(account)
                }
                Err(error) => {
                    let path = self.home().join("config.toml");
                    if crate::settings_live::checked_read(self.home())
                        .map_err(|_| StoreError::Io)?
                        .as_deref()
                        != Some(written.as_str())
                    {
                        return Err(StoreError::Io);
                    }
                    match previous {
                        Some(text) => self.atomic_write(&path, text.as_bytes())?,
                        None => fs::remove_file(path).map_err(|_| StoreError::Io)?,
                    }
                    Err(error)
                }
            };
        }
        self.update_metadata_unlocked(id, update)
    }

    pub(crate) fn update_metadata_unlocked(
        &self,
        id: &str,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        self.update_metadata_with_cause_unlocked(
            id,
            MetadataCause::Mutation(MetadataMutation::Ordinary),
            update,
        )
    }

    /// Caller holds transaction() through classification, persistence and mint.
    pub(crate) fn update_metadata_with_cause_unlocked(
        &self,
        id: &str,
        cause: MetadataCause<'_>,
        update: impl FnOnce(&mut Account),
    ) -> Result<Account, StoreError> {
        match cause {
            MetadataCause::Mutation(cause) => {
                self.before_mutation(BeforeAccountMutation::Metadata { id, cause });
            }
            MetadataCause::UsageReport(report) => {
                if self.path(id).is_ok() {
                    self.selection.revoke(Some(id));
                    report.before_store_mutation(id);
                }
            }
        }
        let mut record = self.read(id)?;
        if self.writes_stopped() {
            return Ok(record.account);
        }
        let current = record.account.clone();
        if record.account.expire_health(chrono::Utc::now()) {
            self.before_mutation(BeforeAccountMutation::HealthExpiry { id });
        }
        update(&mut record.account);
        Self::validate(&record.account)?;
        if record.account.id != current.id
            || record.account.identity != current.identity
            || record.account.source != current.source
            || record.account.token_meta != current.token_meta
            || record.account.generation != current.generation
        {
            return Err(StoreError::InvalidData);
        }
        if record.account == current {
            return Ok(current);
        }
        self.write_metadata_record(record, current.generation)
    }

    fn write_metadata_record(
        &self,
        mut record: Record,
        generation: u64,
    ) -> Result<Account, StoreError> {
        let previous = self.read(&record.account.id)?.account;
        Self::check_generation(Some(generation), Some(previous.generation))?;
        record.account.generation = generation.checked_add(1).ok_or(StoreError::InvalidData)?;
        let bytes = serde_json::to_vec_pretty(&record).map_err(|_| StoreError::InvalidData)?;
        self.atomic_write(&self.path(&record.account.id)?, &bytes)?;
        self.remember_reserve_account(&record.account);
        self.notify(&record.account, &previous.health);
        Ok(record.account)
    }

    pub fn tokens(&self, account: &Account) -> Result<Tokens, StoreError> {
        let _guard = self.transaction()?;
        self.tokens_unlocked(account)
    }

    /// Same credential read as ordinary collection. A listed row may be older
    /// than the file by now: usage, renewals and names are saved at any time. The
    /// current row replaces it under the gate that covers the credential, so a
    /// save between the two reads cannot make a usable account look unusable.
    pub(crate) fn selection_credentials_now(
        &self,
        account: &mut Account,
    ) -> (bool, Option<StoreUnavailableEvidence>) {
        let Ok(_guard) = self.transaction() else {
            return (false, None);
        };
        if self.writes_stopped() {
            return (false, None);
        }
        if let Ok(record) = self.read(&account.id)
            && record.account.generation > account.generation
        {
            *account = record.account;
        }
        self.selection_credentials_unlocked(account)
    }

    /// A generation race is not evidence of unusable credentials and cannot
    /// authorize relocation.
    #[cfg(test)]
    pub(crate) fn selection_credentials(
        &self,
        account: &Account,
    ) -> (bool, Option<StoreUnavailableEvidence>) {
        let Ok(_guard) = self.transaction() else {
            return (false, None);
        };
        if self.writes_stopped() {
            return (false, None);
        }
        self.selection_credentials_unlocked(account)
    }

    fn selection_credentials_unlocked(
        &self,
        account: &Account,
    ) -> (bool, Option<StoreUnavailableEvidence>) {
        match self.tokens_unlocked(account) {
            Ok(tokens) if !tokens.access_token.is_empty() => (true, None),
            Err(StoreError::GenerationConflict { .. }) => (false, None),
            _ => (false, Some(self.selection.credential(account))),
        }
    }

    /// A successful lookup of actual absence, never absence from a candidate
    /// list. Mutation revokes the fact before a replacement can be written.
    pub(crate) fn selection_absence(&self, id: &str) -> Option<StoreUnavailableEvidence> {
        let _guard = self.transaction().ok()?;
        if self.writes_stopped() {
            return None;
        }
        matches!(self.read(id), Err(StoreError::NotFound)).then(|| self.selection.absent(id))
    }

    pub(crate) fn tokens_unlocked(&self, account: &Account) -> Result<Tokens, StoreError> {
        let record = self.read(&account.id)?;
        Self::check_generation(Some(account.generation), Some(record.account.generation))?;
        if record.takeover_receipt.as_ref().is_some_and(|r| r.fenced()) {
            return Err(StoreError::InvalidData);
        }
        self.protector
            .decrypt(&record.account.id, &record.secret_dpapi_b64)
    }

    // None은 신규 생성, Some(N)은 N에서 읽은 메타데이터의 갱신이다.
    pub fn save(
        &self,
        account: &Account,
        tokens: &Tokens,
        expected: Option<u64>,
    ) -> Result<Account, StoreError> {
        let _guard = self.transaction()?;
        self.save_unlocked(account, tokens, expected)
    }

    /// Replace existing credentials under an exact generation fence. No identity,
    /// source, settings or health edits are accepted, except the existing explicit
    /// StoreError -> Ready recovery used after a successfully persisted rotation.
    /// A prehook is an attempt notification only, including on rejection/failure.
    pub fn save_credentials(
        &self,
        account: &Account,
        tokens: &Tokens,
        expected_generation: u64,
    ) -> Result<Account, StoreError> {
        let _guard = self.transaction()?;
        self.save_record_with_credentials_unlocked(
            account,
            tokens,
            Some(expected_generation),
            None,
            Some(expected_generation),
        )
    }

    pub(crate) fn save_unlocked(
        &self,
        account: &Account,
        tokens: &Tokens,
        expected: Option<u64>,
    ) -> Result<Account, StoreError> {
        self.save_record_unlocked(account, tokens, expected, None)
    }

    /// Only OAuth completion calls this, after same-user matching under the
    /// account transaction. The atomic receipt is the old operation's tombstone
    /// even if the following journal compaction cannot be written immediately.
    pub(super) fn save_login_unlocked(
        &self,
        account: &Account,
        tokens: &Tokens,
        expected: Option<u64>,
    ) -> Result<Account, StoreError> {
        use super::takeover::{Receipt, ReceiptState};
        self.before_mutation(BeforeAccountMutation::FullSave { id: &account.id });
        let previous = match self.read(&account.id) {
            Ok(record) => record.takeover_receipt,
            Err(StoreError::NotFound) => None,
            Err(error) => return Err(error),
        };
        if let Some(before) = previous.filter(|r| r.fenced()) {
            if account.source != super::Source::Oauth || account.token_meta.refresh_uncertain {
                return Err(StoreError::InvalidData);
            }
            self.reconcile_retirement_unlocked(&before)?;
            let after = Receipt {
                operation: before.operation.clone(),
                state: ReceiptState::Superseded,
            };
            let saved = self.save_record_unlocked(
                account,
                tokens,
                expected,
                Some((Some(&before), &after)),
            )?;
            // Account+new family+Superseded are already durable. Startup and old
            // commit replay finish this same journal without source/token use.
            let _ = self.complete_takeover_journal_unlocked(&saved.id, &after);
            Ok(saved)
        } else {
            self.save_unlocked(account, tokens, expected)
        }
    }

    /// Identity evidence for fresh OAuth matching only. Return no credentials
    /// and keep all general token-read fences intact, including for legacy IDs.
    pub(super) fn login_codex_user_unlocked(
        &self,
        account: &Account,
        workspace: &str,
    ) -> Result<Option<String>, StoreError> {
        let record = self.read(&account.id)?;
        Self::check_generation(Some(account.generation), Some(record.account.generation))?;
        if matches!(
            record.account.source,
            super::Source::Cpa {
                mode: super::ImportMode::Linked,
                ..
            }
        ) {
            return Err(StoreError::InvalidData);
        }
        let tokens = self
            .protector
            .decrypt(&record.account.id, &record.secret_dpapi_b64)?;
        Ok(super::import::codex_user_id(&tokens, workspace))
    }

    fn read_takeover_unlocked(
        &self,
        operation: &str,
    ) -> Result<super::takeover::Journal, StoreError> {
        let path = self.takeover_journal_path(operation)?;
        let bytes = self
            .read_takeover_bytes(&path)?
            .ok_or(StoreError::InvalidData)?;
        let journal: super::takeover::Journal =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
        journal.validate()?;
        if journal.operation != operation {
            return Err(StoreError::InvalidData);
        }
        Ok(journal)
    }

    fn reconcile_retirement_unlocked(
        &self,
        receipt: &super::takeover::Receipt,
    ) -> Result<(), StoreError> {
        let mut journal = self.read_takeover_unlocked(&receipt.operation)?;
        if journal.retirement_started && !journal.retired && !journal.keep_source {
            let retired =
                super::takeover_native::retirement_evidence(&journal.source, &journal.destination)
                    .unwrap_or(false);
            if retired {
                journal.retired = true;
                // New OAuth is independent evidence. Failure to refine the old
                // journal must not prevent its atomic supersession tombstone.
                let _ = self.write_takeover_journal_unlocked(&journal);
            }
        }
        Ok(())
    }

    fn save_record_unlocked(
        &self,
        account: &Account,
        tokens: &Tokens,
        expected: Option<u64>,
        receipt_change: Option<(Option<&super::takeover::Receipt>, &super::takeover::Receipt)>,
    ) -> Result<Account, StoreError> {
        self.save_record_with_credentials_unlocked(account, tokens, expected, receipt_change, None)
    }

    fn save_record_with_credentials_unlocked(
        &self,
        account: &Account,
        tokens: &Tokens,
        expected: Option<u64>,
        receipt_change: Option<(Option<&super::takeover::Receipt>, &super::takeover::Receipt)>,
        credential_generation: Option<u64>,
    ) -> Result<Account, StoreError> {
        match credential_generation {
            Some(expected_generation) => {
                self.before_mutation(BeforeAccountMutation::CredentialSave {
                    id: &account.id,
                    expected_generation,
                    refresh_uncertain: account.token_meta.refresh_uncertain,
                })
            }
            None => self.before_mutation(BeforeAccountMutation::FullSave { id: &account.id }),
        }
        Self::validate(account)?;
        let old = match self.read(&account.id) {
            Ok(record) => Some(record),
            Err(StoreError::NotFound) => None,
            Err(error) => return Err(error),
        };
        if old.as_ref().is_some_and(|old| {
            old.account.identity.canonical_key() != account.identity.canonical_key()
        }) {
            return Err(StoreError::IdentityCollision);
        }
        Self::check_generation(expected, old.as_ref().map(|old| old.account.generation))?;
        // A response to this exact fenced write-ahead operation is independent
        // proof of rotation. Native Claude has no prior refresh timestamp and
        // a legitimate refreshed expiry may be shorter than its imported one.
        let takeover_rotation = receipt_change.is_some_and(|(before, next)| {
            before.is_some_and(|before| before.operation == next.operation
                && before.state == super::takeover::ReceiptState::Started)
                && matches!(&next.state, super::takeover::ReceiptState::Finished { result } if result.ok)
        });
        let fresh_login = receipt_change.is_some_and(|(before, next)| {
            before.is_some_and(|r| r.fenced() && r.operation == next.operation)
                && next.state == super::takeover::ReceiptState::Superseded
                && account.source == super::Source::Oauth
                && !account.token_meta.refresh_uncertain
        });
        if !takeover_rotation
            && !fresh_login
            && old.as_ref().is_some_and(|old| {
                account
                    .token_meta
                    .compare(&old.account.token_meta)
                    .is_some_and(|order| order.is_lt())
            })
        {
            return Err(StoreError::OlderToken);
        }
        if expected.is_some_and(|n| n != account.generation) {
            return Err(StoreError::InvalidData);
        }
        if credential_generation.is_some()
            && !old
                .as_ref()
                .is_some_and(|old| Self::credential_metadata_matches(&old.account, account))
        {
            return Err(StoreError::InvalidData);
        }
        let previous_receipt = old.as_ref().and_then(|r| r.takeover_receipt.as_ref());
        let receipt = if let Some((expected_receipt, next)) = receipt_change {
            next.validate()?;
            if previous_receipt != expected_receipt
                || previous_receipt.is_some_and(|old| !old.permits(next))
                || (previous_receipt.is_none()
                    && next.state != super::takeover::ReceiptState::Installed)
            {
                return Err(StoreError::InvalidData);
            }
            if next.state == super::takeover::ReceiptState::Started
                && !account.token_meta.refresh_uncertain
            {
                return Err(StoreError::InvalidData);
            }
            Some(next.clone())
        } else {
            if previous_receipt.is_some_and(|r| r.fenced()) {
                return Err(StoreError::InvalidData);
            }
            previous_receipt.cloned()
        };
        let mut updated = account.clone();
        let mut restored_policy = None;
        if old.is_none() {
            let config =
                crate::config::Config::load(self.home()).map_err(|_| StoreError::InvalidData)?;
            if let Some(settings) = config.accounts.get(&account.id) {
                updated.reserve_5h = settings.reserve_5h;
                updated.reserve_7d = settings.reserve_7d;
                restored_policy = settings.quota_policy;
            }
        }
        let adopting = old.as_ref().is_some_and(|old| {
            matches!(
                &old.account.source,
                super::Source::Cpa {
                    mode: super::ImportMode::Linked,
                    ..
                }
            )
        }) && matches!(
            &account.source,
            super::Source::Cpa {
                mode: super::ImportMode::Adopted,
                ..
            }
        );
        if !adopting
            && old
                .as_ref()
                .is_some_and(|old| account.token_meta.newer_than(&old.account.token_meta))
        {
            updated.apply_health_signal(super::HealthSignal::NewerLinkedToken, chrono::Utc::now());
        }
        updated.generation = expected
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(StoreError::InvalidData)?;
        // NewerLinkedToken can itself normalize health (including auth/payment
        // expiry). Such a save must use the ordinary FullSave path, not acquire
        // a credential-only classification by hiding the normalized post-state.
        if credential_generation.is_some()
            && !old
                .as_ref()
                .is_some_and(|old| Self::credential_metadata_matches(&old.account, &updated))
        {
            return Err(StoreError::CredentialHealthChange);
        }
        // Both caller and normalized credential-only projections above must
        // remain exact. Only now derive native facts from supplied credentials.
        let plan_changed = if updated.provider == super::Provider::Codex {
            let observation = Self::codex_token_observation(&updated, tokens);
            // A reused ID token is not a fresh plan observation. Failure to read
            // the prior token cannot establish novelty; it never fails refresh.
            let reused = observation.is_some()
                && old.as_ref().is_some_and(|old| {
                    self.protector
                        .decrypt(&old.account.id, &old.secret_dpapi_b64)
                        .map_or(true, |stored| stored.id_token == tokens.id_token)
                });
            let (subscription, plan) = observation.unwrap_or((None, None));
            Self::apply_codex_observation(
                &mut updated,
                old.as_ref().map(|old| &old.account),
                subscription,
                plan,
                reused,
            )
        } else {
            false
        };
        let record = Record {
            account: updated.clone(),
            secret_dpapi_b64: self.protector.encrypt(&updated.id, tokens)?,
            takeover_receipt: receipt,
        };
        let bytes = serde_json::to_vec_pretty(&record).map_err(|_| StoreError::InvalidData)?;
        self.atomic_write(&self.path(&account.id)?, &bytes)?;
        self.remember_reserve_account(&updated);
        if let Some(policy) = restored_policy {
            self.set_quota_policy(&account.id, policy);
        }
        self.notify(
            &updated,
            old.as_ref()
                .map(|old| &old.account.health)
                .unwrap_or(&Health::Ready),
        );
        if plan_changed {
            let observer = self
                .plan_observer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(observer) = observer {
                observer(
                    &updated,
                    old.as_ref().and_then(|old| old.account.plan.as_deref()),
                );
            }
        }
        Ok(updated)
    }

    // Claims describe a proven account/user; they never authorize requests.
    // A missing/malformed/mismatched token is bounded absence, not an auth error.
    fn codex_token_observation(
        account: &Account,
        tokens: &Tokens,
    ) -> Option<(Option<super::SubscriptionMetadata>, Option<String>)> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let super::Identity::Codex {
            account_id,
            user_id: Some(user_id),
            ..
        } = &account.identity
        else {
            return None;
        };
        if account.provider != super::Provider::Codex || account_id.is_empty() || user_id.is_empty()
        {
            return None;
        }
        let token = tokens
            .id_token
            .as_deref()
            .filter(|token| token.len() <= 256 * 1024)?;
        let mut parts = token.split('.');
        let header = parts.next()?;
        let payload = parts.next()?;
        let signature = parts.next()?;
        if header.is_empty() || payload.is_empty() || signature.is_empty() || parts.next().is_some()
        {
            return None;
        }
        let payload = zeroize::Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).ok()?);
        let claims: serde_json::Value = serde_json::from_slice(&payload).ok()?;
        let auth = &claims["https://api.openai.com/auth"];
        if auth["chatgpt_account_id"].as_str()? != account_id
            || auth["chatgpt_user_id"].as_str()? != user_id
        {
            return None;
        }
        let plan = auth["chatgpt_plan_type"]
            .as_str()
            .filter(|plan| {
                matches!(
                    *plan,
                    "free"
                        | "plus"
                        | "pro"
                        | "prolite"
                        | "promax"
                        | "team"
                        | "business"
                        | "enterprise"
                        | "edu"
                        | "go"
                        | "max"
                )
            })
            .map(str::to_owned);
        Some((super::subscription::from_codex_auth(auth), plan))
    }

    fn apply_codex_observation(
        updated: &mut Account,
        previous: Option<&Account>,
        subscription: Option<super::SubscriptionMetadata>,
        plan: Option<String>,
        reused: bool,
    ) -> bool {
        let previous_subscription = previous
            .and_then(|old| old.subscription.as_ref())
            .or(updated.subscription.as_ref());
        updated.subscription = match subscription {
            Some(subscription) => Some(subscription.with_previous_codex(previous_subscription)),
            None => previous_subscription.cloned(),
        };
        // Full login/import saves can carry an earlier plan too. Preserve the
        // committed observation unless this exact supplied token proves newer.
        if let Some(previous) = previous.filter(|old| old.plan_observed_at.is_some()) {
            updated.plan = previous.plan.clone();
        }
        // An incoming OAuth stamp is not the persisted baseline. In particular,
        // it must not tie and suppress this supplied token's fresh observation.
        updated.plan_observed_at = previous.and_then(|old| old.plan_observed_at);
        if reused || updated.token_meta.refresh_uncertain {
            return false;
        }
        let Some(observed_at) = updated.token_meta.last_refresh_at else {
            return false;
        };
        let Some(plan) = plan else {
            return false;
        };
        if updated
            .plan_observed_at
            .is_some_and(|prior| observed_at <= prior)
        {
            return false;
        }
        let changed =
            previous.is_some_and(|previous| previous.plan.as_deref() != Some(plan.as_str()));
        updated.plan = Some(plan);
        updated.plan_observed_at = Some(observed_at);
        changed
    }

    fn credential_metadata_matches(before: &Account, after: &Account) -> bool {
        let mut permitted = before.clone();
        permitted.token_meta = after.token_meta.clone();
        // CAS validation checks the requested generation; persistence advances it.
        permitted.generation = after.generation;
        if matches!(
            before.health,
            Health::Cooling {
                reason: super::HealthReason::StoreError,
                ..
            }
        ) && after.health == Health::Ready
            && !after.token_meta.refresh_uncertain
            && after.token_meta.newer_than(&before.token_meta)
        {
            permitted.health = Health::Ready;
        }
        // Compare the complete metadata: newly added settings default to denied.
        permitted == *after
    }

    fn check_generation(expected: Option<u64>, actual: Option<u64>) -> Result<(), StoreError> {
        if expected == actual {
            Ok(())
        } else {
            Err(StoreError::GenerationConflict { expected, actual })
        }
    }

    fn validate(account: &Account) -> Result<(), StoreError> {
        if account.reserve_5h > 100
            || account.reserve_7d > 100
            || account.schema != 1
            || account.id != account.identity.id()
            || account.provider != account.identity.provider()
            || account
                .subscription
                .as_ref()
                .is_some_and(|s| s.provider() != account.provider)
            || matches!(&account.health, super::Health::Cooling { scope, .. }
                if scope != "account" && scope.strip_prefix("model:").is_none_or(|model| model.is_empty()))
        {
            return Err(StoreError::InvalidData);
        }
        Ok(())
    }

    fn path(&self, id: &str) -> Result<PathBuf, StoreError> {
        let valid = (id.starts_with("cl-") || id.starts_with("cx-"))
            && id.len() == 9
            && id[3..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
        if !valid {
            return Err(StoreError::InvalidData);
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    pub(crate) fn remove_login_record_unlocked(&self, id: &str) -> Result<(), StoreError> {
        self.before_mutation(BeforeAccountMutation::Retire { id });
        if self.writes_stopped() {
            return Err(StoreError::LeaseUnavailable);
        }
        if let Some(receipt) = self.read(id)?.takeover_receipt {
            if receipt.fenced() {
                return Err(StoreError::InvalidData);
            }
            self.complete_takeover_journal_unlocked(id, &receipt)?;
        }
        fs::remove_file(self.path(id)?).map_err(|_| StoreError::Io)
    }

    /// Removes one account file. Bindings and the upstream account are not touched.
    /// Takes the store transaction; callers that already hold it use
    /// `delete_account_unlocked`.
    pub fn delete_account(&self, id: &str) -> Result<(), DeleteError> {
        let _guard = self.transaction()?;
        self.delete_account_unlocked(id)
    }

    /// Caller holds the store transaction. Every refusal happens before any change,
    /// so a refused delete leaves the file and the selection grants as they were.
    pub(crate) fn delete_account_unlocked(&self, id: &str) -> Result<(), DeleteError> {
        let path = self.path(id).map_err(|_| DeleteError::NotFound)?;
        if self.writes_stopped() {
            return Err(DeleteError::Busy);
        }
        let record = match self.read(id) {
            Ok(record) => record,
            Err(StoreError::NotFound) => return Err(DeleteError::NotFound),
            Err(error) => return Err(error.into()),
        };
        // A fenced takeover has consumed or may consume the refresh token; its
        // owner finishes or supersedes it first. A login migration names the ids
        // it is moving between and must complete before either file goes away.
        if record
            .takeover_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.fenced())
            || self.login_migration_names(id)?
        {
            return Err(DeleteError::Busy);
        }
        self.before_mutation(BeforeAccountMutation::Retire { id });
        // A finished operation's journal must record its result before the
        // account that owns it disappears, or startup recovery would reject it.
        if let Some(receipt) = &record.takeover_receipt {
            self.complete_takeover_journal_unlocked(id, receipt)?;
        }
        match fs::remove_file(path) {
            Ok(()) => {
                // 대기 중인 전송이 삭제된 계정의 옛 허가를 재사용하지 못하게 한다.
                {
                    let mut speeds = self.codex_speed.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(previous) = speeds.reserve_recheck.get_mut(id) {
                        previous.user_state = crate::accounts::UserState::Disabled;
                    }
                    speeds.admitted.remove(id);
                    self.invalidate_pace();
                }
                self.policies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(id);
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(DeleteError::NotFound)
            }
            Err(_) => Err(StoreError::Io.into()),
        }
    }

    /// True when the pending login migration marker moves `id`; an unreadable
    /// marker is treated as naming it.
    fn login_migration_names(&self, id: &str) -> Result<bool, StoreError> {
        let bytes = match crate::platform::read_private_bytes(
            &self.dir.join(".login-migration"),
            4 * 1024 * 1024,
        ) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(StoreError::Io),
        };
        let Ok(marker) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(true);
        };
        Ok(marker["old"] == id || marker["new"] == id)
    }

    pub(crate) fn begin_login_migration(
        &self,
        old: &str,
        new: &str,
        resolved_identity: &super::Identity,
    ) -> Result<(), StoreError> {
        // Revoke both even if preparation fails before either save/remove.
        for id in [old, new] {
            self.before_mutation(BeforeAccountMutation::Retire { id });
        }
        self.check_login_migration_clear()?;
        for id in [old, new] {
            match self.read(id) {
                Ok(record) if record.takeover_receipt.as_ref().is_some_and(|r| r.fenced()) => {
                    return Err(StoreError::InvalidData);
                }
                Ok(_) | Err(StoreError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        self.path(old)?;
        self.path(new)?;
        let old_identity = self.read(old)?.account.identity;
        self.atomic_write(
            &self.dir.join(".login-migration"),
            serde_json::json!({"old":old,"new":new,"proof":{
                "old_identity":old_identity,"resolved_identity":resolved_identity
            }})
            .to_string()
            .as_bytes(),
        )
    }
    pub(crate) fn check_login_migration_clear(&self) -> Result<(), StoreError> {
        match fs::symlink_metadata(self.dir.join(".login-migration")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Ok(_) => Err(StoreError::InvalidData),
            Err(_) => Err(StoreError::Io),
        }
    }
    pub(crate) fn finish_login_migration(&self) -> Result<(), StoreError> {
        if self.writes_stopped() {
            return Err(StoreError::LeaseUnavailable);
        }
        fs::remove_file(self.dir.join(".login-migration")).map_err(|_| StoreError::Io)
    }
    fn recover_login_migration(&self) -> Result<(), StoreError> {
        let bytes = match crate::platform::read_private_bytes(
            &self.dir.join(".login-migration"),
            4 * 1024 * 1024,
        ) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(StoreError::Io),
        };
        #[derive(Deserialize)]
        struct Proof {
            old_identity: super::Identity,
            resolved_identity: super::Identity,
        }
        #[derive(Deserialize)]
        struct Migration {
            old: String,
            new: String,
            #[serde(default)]
            proof: Option<Proof>,
        }
        let migration: Migration =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
        if migration.old == migration.new {
            return Err(StoreError::InvalidData);
        }
        self.path(&migration.old)?;
        self.path(&migration.new)?;
        match self.read(&migration.new) {
            Ok(new) if matches!(new.account.source, super::Source::Oauth) => {
                // A metadata-valid replacement must also contain usable credentials
                // before recovery removes the only old token record.
                let _tokens = self
                    .protector
                    .decrypt(&new.account.id, &new.secret_dpapi_b64)?;
                match self.read(&migration.old) {
                    Ok(mut old) => {
                        // The transaction authorized this replacement before journaling.
                        // Recovery uses immutable identity evidence, never live CPA state.
                        let authorized = if let Some(proof) = &migration.proof {
                            proof.old_identity == old.account.identity
                                && (super::login::matches(
                                    &proof.old_identity,
                                    &proof.resolved_identity,
                                ) || matches!(
                                    (&proof.old_identity, &proof.resolved_identity),
                                    (super::Identity::Codex { account_id: a, user_id: None, .. },
                                     super::Identity::Codex { account_id: b, user_id: Some(_), .. }) if a == b
                                ))
                                && super::login::matches(
                                    &proof.resolved_identity,
                                    &new.account.identity,
                                )
                        } else {
                            super::login::matches(&old.account.identity, &new.account.identity)
                        };
                        if authorized {
                            self.remove_login_record_unlocked(&migration.old)?;
                        } else if migration.proof.is_none()
                            && matches!(
                                old.account.source,
                                super::Source::Cpa {
                                    mode: super::ImportMode::Linked,
                                    ..
                                }
                            )
                            && matches!(
                                (&old.account.identity, &new.account.identity),
                                (super::Identity::Codex { account_id: a, user_id: None, .. },
                                 super::Identity::Codex { account_id: b, user_id: Some(_), .. }) if a == b
                            )
                        {
                            // Old journals lack the proof needed to delete either family.
                            // Preserve both and stop placing requests on the legacy record.
                            old.account.user_state = super::UserState::Disabled;
                            let generation = old.account.generation;
                            self.write_metadata_record(old, generation)?;
                            tracing::warn!(
                                code = "login_migration_legacy_retained",
                                "사용자 근거가 없는 이전 로그인 복구 기록: 두 계정을 보존하고 기존 연결 계정을 비활성화했습니다."
                            );
                        } else {
                            return Err(StoreError::IdentityCollision);
                        }
                    }
                    Err(StoreError::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(StoreError::NotFound) => {}
            _ => return Err(StoreError::InvalidData),
        }
        self.finish_login_migration()?;
        tracing::warn!(
            code = "login_migration_recovered",
            "중단된 로그인 변경을 저장된 복구 기록으로 복구했습니다."
        );
        Ok(())
    }

    fn read(&self, id: &str) -> Result<Record, StoreError> {
        let record = Self::read_path(&self.path(id)?)?;
        if record.account.id != id {
            return Err(StoreError::InvalidData);
        }
        Ok(record)
    }

    fn read_path(path: &Path) -> Result<Record, StoreError> {
        let bytes =
            crate::platform::read_private_bytes(path, 4 * 1024 * 1024).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    StoreError::NotFound
                } else {
                    StoreError::Io
                }
            })?;
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
        Self::validate(&record.account)?;
        if let Some(receipt) = &record.takeover_receipt {
            receipt.validate()?;
            if receipt.state == super::takeover::ReceiptState::Started
                && !record.account.token_meta.refresh_uncertain
            {
                return Err(StoreError::InvalidData);
            }
        }
        Ok(record)
    }

    fn complete_takeover_journal_unlocked(
        &self,
        id: &str,
        receipt: &super::takeover::Receipt,
    ) -> Result<(), StoreError> {
        use super::takeover::{Journal, ReceiptState};
        let (result, superseded) = match &receipt.state {
            ReceiptState::Finished { result } => (result.clone(), false),
            ReceiptState::Superseded => (
                super::takeover::Verification {
                    ok: false,
                    token_expires_at: None,
                },
                true,
            ),
            _ => return Err(StoreError::InvalidData),
        };
        let path = self.takeover_journal_path(&receipt.operation)?;
        let bytes = self
            .read_takeover_bytes(&path)?
            .ok_or(StoreError::InvalidData)?;
        let mut journal: Journal =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
        journal.validate()?;
        let refined = superseded
            && journal.retirement_started
            && !journal.retired
            && !journal.keep_source
            && super::takeover_native::retirement_evidence(&journal.source, &journal.destination)
                .unwrap_or(false);
        if refined {
            journal.retired = true;
        }
        if journal.operation != receipt.operation
            || journal.account.id != id
            || (!journal.retired && !superseded)
        {
            return Err(StoreError::InvalidData);
        }
        if let Some(saved) = &journal.result {
            return if *saved == result && journal.superseded == superseded {
                if refined {
                    self.write_takeover_journal_unlocked(&journal)
                } else {
                    Ok(())
                }
            } else {
                Err(StoreError::InvalidData)
            };
        }
        journal.result = Some(result);
        journal.superseded = superseded;
        journal.protected_tokens = None;
        self.write_takeover_journal_unlocked(&journal)
    }

    fn recover_takeovers(&self) -> Result<(), StoreError> {
        let journals = self.takeover_journals()?;
        let _guard = self.transaction()?;
        for account in Self::read_metadata_dir(&self.dir)? {
            let record = self.read(&account.id)?;
            let Some(receipt) = record.takeover_receipt else {
                continue;
            };
            let journal = journals
                .iter()
                .find(|j| j.operation == receipt.operation)
                .ok_or(StoreError::InvalidData)?;
            if journal.account.id != account.id
                || journal.account.identity != account.identity
                || (!matches!(
                    receipt.state,
                    super::takeover::ReceiptState::Installed
                        | super::takeover::ReceiptState::Superseded
                ) && !journal.retired)
                || (journal.result.is_some() && receipt.fenced())
            {
                return Err(StoreError::InvalidData);
            }
            if !receipt.fenced() {
                self.complete_takeover_journal_unlocked(&account.id, &receipt)?;
            }
        }
        // A published but incomplete operation cannot lose its marker. Prepared
        // intents without a marker have not consumed tokens; the original store
        // generation must still pass CAS if explicitly resumed later.
        for journal in journals {
            if journal.retired && journal.result.is_none() {
                let receipt = self
                    .read(&journal.account.id)?
                    .takeover_receipt
                    .ok_or(StoreError::InvalidData)?;
                if receipt.operation != journal.operation {
                    return Err(StoreError::InvalidData);
                }
            }
        }
        Ok(())
    }

    fn atomic_write(&self, destination: &Path, bytes: &[u8]) -> Result<(), StoreError> {
        if self.writes_stopped() {
            return Err(StoreError::LeaseUnavailable);
        }
        // 상태가 그대로인 계정·토큰 조회와 달리 사용량 보고에 따른 저장도 포함한다.
        self.invalidate_pace();
        crate::platform::atomic_write_account(&self.dir, destination, bytes)
    }
}

// The existing isolated m1b harness compiles credentials.rs as source. Keep
// these internal in production and expose only to explicit testkit builds.
macro_rules! takeover_store_api {
    ($visibility:vis) => {
        #[doc(hidden)]
        impl AccountStore {
    $visibility fn takeover_receipt(&self, id: &str) -> Result<Option<super::takeover::Receipt>, StoreError> {
        let _guard = self.transaction()?;
        Ok(self.read(id)?.takeover_receipt)
    }

    $visibility fn takeover_fenced(&self, id: &str) -> Result<bool, StoreError> {
        Ok(self.takeover_receipt(id)?.is_some_and(|r| r.fenced()))
    }
    $visibility fn takeover_fenced_ids(&self) -> Result<std::collections::BTreeSet<String>, StoreError> {
        let _guard = self.transaction()?;
        let mut ids = std::collections::BTreeSet::new();
        for account in Self::read_metadata_dir(&self.dir)? {
            if self.read(&account.id)?.takeover_receipt.as_ref().is_some_and(|r| r.fenced()) { ids.insert(account.id); }
        }
        Ok(ids)
    }

    $visibility fn takeover_tokens(&self, account: &Account, operation: &str) -> Result<Tokens, StoreError> {
        let _guard = self.transaction()?;
        let record = self.read(&account.id)?;
        Self::check_generation(Some(account.generation), Some(record.account.generation))?;
        if record.takeover_receipt.as_ref().is_none_or(|r| r.operation != operation || r.state == super::takeover::ReceiptState::Superseded) { return Err(StoreError::InvalidData); }
        self.protector.decrypt(&record.account.id, &record.secret_dpapi_b64)
    }

    $visibility fn save_takeover_receipt(
        &self, account: &Account, tokens: &Tokens, expected: Option<u64>,
        before: Option<&super::takeover::Receipt>, after: &super::takeover::Receipt,
    ) -> Result<Account, StoreError> {
        let _guard = self.transaction()?;
        self.save_record_unlocked(account, tokens, expected, Some((before, after)))
    }

    /// Caller holds the existing per-account token gate; store lock is short.
    $visibility fn finish_takeover_attempt(
        &self, id: &str, operation: &str, result: super::takeover::Verification,
        terminal: Option<String>,
    ) -> Result<Account, StoreError> {
        use super::takeover::{Receipt, ReceiptState};
        let _guard = self.transaction()?;
        self.before_mutation(BeforeAccountMutation::FullSave { id });
        let record = self.read(id)?;
        let before = record.takeover_receipt.as_ref().ok_or(StoreError::InvalidData)?;
        if before.operation != operation || before.state != ReceiptState::Started {
            return Err(StoreError::InvalidData);
        }
        let tokens = self.protector.decrypt(&record.account.id, &record.secret_dpapi_b64)?;
        let mut account = record.account;
        account.token_meta.refresh_uncertain = false;
        // A completed receipt suppresses duplicate POSTs. It does not prove
        // that the original Claude credentials were successfully rotated.
        let terminal = terminal.or_else(|| {
            (!result.ok && account.provider == super::Provider::Claude)
                .then(|| "takeover_unverified".to_owned())
        });
        if let Some(reason) = terminal {
            account.apply_health_signal(super::HealthSignal::TerminalRefresh { reason }, chrono::Utc::now());
        }
        let next = Receipt { operation: operation.to_owned(), state: ReceiptState::Finished { result } };
        self.save_record_unlocked(&account, &tokens, Some(account.generation), Some((Some(before), &next)))
    }

    /// Journal extension is deliberately not .json: account enumeration ignores it.
    fn takeover_journal_path(&self, operation: &str) -> Result<PathBuf, StoreError> {
        super::takeover::Receipt { operation: operation.to_owned(), state: super::takeover::ReceiptState::Installed }.validate()?;
        Ok(self.dir.join(format!(".takeover-{operation}.journal")))
    }
    $visibility fn read_takeover_journal(&self, operation: &str) -> Result<Option<super::takeover::Journal>, StoreError> {
        let _guard = self.transaction()?;
        let path = self.takeover_journal_path(operation)?;
        let Some(bytes) = self.read_takeover_bytes(&path)? else { return Ok(None); };
        let journal: super::takeover::Journal = serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
        if journal.operation != operation || journal.schema != 1 { return Err(StoreError::InvalidData); }
        journal.validate()?;
        Ok(Some(journal))
    }
    fn write_takeover_journal_unlocked(&self, journal: &super::takeover::Journal) -> Result<(), StoreError> {
        let path = self.takeover_journal_path(&journal.operation)?;
        journal.validate()?;
        if let Some(bytes) = self.read_takeover_bytes(&path)? {
            let old: super::takeover::Journal = serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
            old.validate()?;
            let mut old_account = old.account.clone();
            old_account.generation = journal.account.generation;
            if old.inspect_digest != journal.inspect_digest || old.source != journal.source
                || old.retry_of != journal.retry_of
                || old.account.id != journal.account.id || old.provider != journal.provider
                || old.operation != journal.operation || old.expected != journal.expected
                || old_account != journal.account
                || old.replace != journal.replace || old.keep_source != journal.keep_source
                || old.destination != journal.destination || old.requested_path != journal.requested_path
                || (old.retired && !journal.retired) || (old.result.is_some() && old.result != journal.result)
                || (old.retirement_started && !journal.retirement_started)
                || (old.superseded && !journal.superseded)
                || (journal.protected_tokens.is_some() && old.protected_tokens != journal.protected_tokens)
            { return Err(StoreError::InvalidData); }
        }
        let bytes = serde_json::to_vec_pretty(journal).map_err(|_| StoreError::InvalidData)?;
        self.atomic_write(&path, &bytes)
    }

    $visibility fn takeover_journals(&self) -> Result<Vec<super::takeover::Journal>, StoreError> {
        let _guard = self.transaction()?;
        let mut journals = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|_| StoreError::Io)? {
            let entry = entry.map_err(|_| StoreError::Io)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue; };
            if !name.starts_with(".takeover-") || !name.ends_with(".journal") { continue; }
            if !entry.file_type().map_err(|_| StoreError::Io)?.is_file() { return Err(StoreError::InvalidData); }
            let bytes = self.read_takeover_bytes(&entry.path())?.ok_or(StoreError::Io)?;
            let journal: super::takeover::Journal = serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidData)?;
            journal.validate()?;
            if self.takeover_journal_path(&journal.operation)? != entry.path() { return Err(StoreError::InvalidData); }
            journals.push(journal);
        }
        Ok(journals)
    }

    fn read_takeover_bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        crate::platform::read_takeover_bytes(path)
    }

        }
    };
}
#[cfg(feature = "testkit")]
takeover_store_api!(pub);
#[cfg(not(feature = "testkit"))]
takeover_store_api!(pub(crate));

#[cfg(test)]
mod tests {
    use super::super::{HealthReason, HealthSignal};
    use super::*;
    use chrono::{Duration, Utc};

    fn r18_codex_account() -> Account {
        let mut account = super::super::health::tests::fixture();
        if let super::super::Identity::Codex { user_id, .. } = &mut account.identity {
            *user_id = Some("synthetic-r18-user".into());
        }
        account.id = account.identity.id();
        account
    }

    fn r18_claims(plan: &str, until: &str) -> serde_json::Value {
        serde_json::json!({
            "chatgpt_account_id": "synthetic-hardening", "chatgpt_user_id": "synthetic-r18-user",
            "chatgpt_plan_type": plan,
            "chatgpt_subscription_active_start": "2026-10-01T00:00:00Z",
            "chatgpt_subscription_active_until": until,
            "chatgpt_subscription_last_checked": "2026-10-22T00:00:00Z"
        })
    }

    fn r18_tokens(auth: serde_json::Value) -> Tokens {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let payload =
            serde_json::to_vec(&serde_json::json!({"https://api.openai.com/auth": auth})).unwrap();
        Tokens {
            access_token: "synthetic-r18-access".into(),
            refresh_token: "synthetic-r18-refresh".into(),
            id_token: Some(format!(
                "e30.{}.synthetic-signature",
                URL_SAFE_NO_PAD.encode(payload)
            )),
        }
    }

    fn r18_fullsave_store() -> (tempfile::TempDir, AccountStore) {
        let base = std::env::var_os("QB_TEST_USAGE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.sandbox/r18-store-tests")
            });
        fs::create_dir_all(&base).unwrap();
        let root = qb_testkit::fixture::tempdir_in(base).unwrap();
        let mut config = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        std::io::Write::write_all(&mut config, b"[secrets]\nlinux_backend = \"file-0600\"\n")
            .unwrap();
        config.persist(root.path().join("config.toml")).unwrap();
        let store = AccountStore::acquire(root.path()).unwrap();
        (root, store)
    }

    #[test]
    fn r18_fullsave_absent_observations_preserve_dates_and_only_stamped_plans() {
        for verified in [false, true] {
            for token_kind in 0..4 {
                let (_root, store) = r18_fullsave_store();
                let mut account = r18_codex_account();
                let observed = Utc::now() - Duration::hours(3);
                account.token_meta.last_refresh_at = Some(observed);
                account.token_meta.expires_at = Some(Utc::now() + Duration::days(1));
                let tokens = r18_tokens(r18_claims("pro", "2026-11-01T00:00:00Z"));
                let saved = store.save(&account, &tokens, None).unwrap();
                let until = chrono::DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc);
                let prior = store
                    .update_metadata(&saved.id, |a| {
                        a.plan = Some(if verified { "pro" } else { "free" }.into());
                        a.plan_observed_at = verified.then_some(observed);
                        assert!(
                            a.subscription
                                .as_mut()
                                .unwrap()
                                .mark_codex_end_checked(until, until)
                        );
                    })
                    .unwrap();
                let mut incoming = prior.clone();
                incoming.plan = None;
                incoming.subscription = None;
                incoming.token_meta.last_refresh_at = Some(observed + Duration::hours(1));
                let mut absent = r18_tokens(serde_json::json!({
                    "chatgpt_account_id": "synthetic-hardening",
                    "chatgpt_user_id": "synthetic-r18-user"
                }));
                match token_kind {
                    0 => absent.id_token = None,
                    1 => absent.id_token = Some("synthetic-malformed-token".into()),
                    2 => {} // Matching identity, but no plan/date claims.
                    _ => {
                        absent = r18_tokens(serde_json::json!({
                            "chatgpt_account_id": "synthetic-other-workspace",
                            "chatgpt_user_id": "synthetic-r18-user"
                        }))
                    }
                }
                let updated = store
                    .save(&incoming, &absent, Some(incoming.generation))
                    .unwrap();
                assert_eq!(updated.subscription, prior.subscription);
                assert_eq!(updated.plan.as_deref(), verified.then_some("pro"));
                assert_eq!(updated.plan_observed_at, prior.plan_observed_at);
                assert_eq!(store.read(&updated.id).unwrap().account, updated);
            }
        }
    }

    #[test]
    fn r18_fullsave_oauth_stamp_does_not_suppress_fresh_token_plan() {
        let (_root, store) = r18_fullsave_store();
        let mut account = r18_codex_account();
        let observed = Utc::now() - Duration::hours(2);
        account.plan = Some("plus".into());
        account.plan_observed_at = Some(observed);
        account.token_meta.last_refresh_at = Some(observed);
        account.token_meta.expires_at = Some(Utc::now() + Duration::days(1));
        let token = r18_tokens(r18_claims("pro", "2026-11-01T00:00:00Z"));
        let initial = store.save(&account, &token, None).unwrap();
        assert_eq!(initial.plan.as_deref(), Some("pro"));
        assert_eq!(initial.plan_observed_at, Some(observed));

        let legacy = store
            .update_metadata(&initial.id, |a| {
                a.plan = Some("free".into());
                a.plan_observed_at = None;
            })
            .unwrap();
        let mut incoming = legacy.clone();
        incoming.plan = Some("plus".into());
        incoming.plan_observed_at = Some(observed + Duration::hours(1));
        incoming.token_meta.last_refresh_at = incoming.plan_observed_at;
        let fresh = r18_tokens(r18_claims("promax", "2026-12-01T00:00:00Z"));
        let updated = store
            .save(&incoming, &fresh, Some(incoming.generation))
            .unwrap();
        assert_eq!(updated.plan.as_deref(), Some("promax"));
        assert_eq!(
            updated.plan_observed_at,
            incoming.token_meta.last_refresh_at
        );
        assert_eq!(store.read(&updated.id).unwrap().account, updated);
    }

    #[test]
    fn r18_old_account_omits_optional_native_fields_without_migration() {
        let account = r18_codex_account();
        let raw = serde_json::to_value(&account).unwrap();
        assert!(raw.get("subscription").is_none());
        assert!(raw.get("plan_observed_at").is_none());
        let restored: Account = serde_json::from_value(raw).unwrap();
        assert_eq!(restored, account);
        assert!(restored.subscription.is_none());
        assert!(restored.plan_observed_at.is_none());
    }

    #[test]
    fn r18_codex_claims_require_exact_workspace_and_user_and_known_plan() {
        let account = r18_codex_account();
        let claims = r18_claims("plus", "2026-11-01T00:00:00Z");
        let (subscription, plan) =
            AccountStore::codex_token_observation(&account, &r18_tokens(claims.clone())).unwrap();
        assert_eq!(plan.as_deref(), Some("plus"));
        for tier in ["pro", "prolite", "promax"] {
            let (_, plan) = AccountStore::codex_token_observation(
                &account,
                &r18_tokens(r18_claims(tier, "2026-11-01T00:00:00Z")),
            )
            .unwrap();
            assert_eq!(plan.as_deref(), Some(tier));
        }
        assert!(matches!(
            subscription,
            Some(super::super::SubscriptionMetadata::Codex {
                active_until: Some(_),
                ..
            })
        ));
        for key in ["chatgpt_account_id", "chatgpt_user_id"] {
            let mut mismatch = claims.clone();
            mismatch[key] = serde_json::json!("synthetic-other");
            assert!(
                AccountStore::codex_token_observation(&account, &r18_tokens(mismatch)).is_none()
            );
        }
        let mut legacy = account.clone();
        if let super::super::Identity::Codex { user_id, .. } = &mut legacy.identity {
            *user_id = None;
        }
        assert!(AccountStore::codex_token_observation(&legacy, &r18_tokens(claims)).is_none());
        let mut unknown = r18_claims("private-arbitrary-plan", "invalid-date");
        unknown["chatgpt_subscription_active_start"] = serde_json::Value::Null;
        unknown["chatgpt_subscription_last_checked"] = serde_json::json!(42);
        assert_eq!(
            AccountStore::codex_token_observation(&account, &r18_tokens(unknown)),
            Some((None, None))
        );
        for raw in [None, Some("bad"), Some("a.b.c.d"), Some("e30.@@.signature")] {
            let mut tokens = r18_tokens(serde_json::json!({}));
            tokens.id_token = raw.map(str::to_owned);
            assert!(AccountStore::codex_token_observation(&account, &tokens).is_none());
        }
    }

    #[test]
    fn r18_credential_projection_still_refuses_caller_subscription_plan_and_timestamp_edits() {
        let before = r18_codex_account();
        let date = chrono::DateTime::parse_from_rfc3339("2026-10-22T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        for field in 0..3 {
            let mut caller = before.clone();
            match field {
                0 => {
                    caller.subscription = super::super::subscription::from_codex_auth(&r18_claims(
                        "plus",
                        "2026-11-01T00:00:00Z",
                    ))
                }
                1 => caller.plan = Some("plus".into()),
                _ => caller.plan_observed_at = Some(date),
            }
            assert!(!AccountStore::credential_metadata_matches(&before, &caller));
        }
        let mut mismatched = before;
        mismatched.subscription =
            Some(super::super::SubscriptionMetadata::Claude { created_at: date });
        assert!(matches!(
            AccountStore::validate(&mismatched),
            Err(StoreError::InvalidData)
        ));
    }

    #[test]
    fn r18_token_plan_observation_must_be_strictly_newer_and_not_reused() {
        let observed = chrono::DateTime::parse_from_rfc3339("2026-10-22T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut previous = r18_codex_account();
        previous.plan = Some("plus".into());
        previous.plan_observed_at = Some(observed);
        for (delta, reused, expected) in [
            (-1, false, false),
            (0, false, false),
            (1, true, false),
            (1, false, true),
        ] {
            let mut next = previous.clone();
            next.token_meta.last_refresh_at = Some(observed + Duration::seconds(delta));
            assert_eq!(
                AccountStore::apply_codex_observation(
                    &mut next,
                    Some(&previous),
                    None,
                    Some("pro".into()),
                    reused
                ),
                expected
            );
            assert_eq!(
                next.plan.as_deref(),
                Some(if expected { "pro" } else { "plus" })
            );
            assert_eq!(
                next.plan_observed_at,
                Some(if expected {
                    observed + Duration::seconds(delta)
                } else {
                    observed
                })
            );
        }
        for (known_plan, timestamp, uncertain) in [
            (None, Some(observed + Duration::seconds(1)), false),
            (Some("pro".into()), None, false),
            (
                Some("pro".into()),
                Some(observed + Duration::seconds(1)),
                true,
            ),
        ] {
            let mut next = previous.clone();
            next.token_meta.last_refresh_at = timestamp;
            next.token_meta.refresh_uncertain = uncertain;
            assert!(!AccountStore::apply_codex_observation(
                &mut next,
                Some(&previous),
                None,
                known_plan,
                false
            ));
            assert_eq!(next.plan, previous.plan);
            assert_eq!(next.plan_observed_at, previous.plan_observed_at);
        }
    }

    #[test]
    fn r18_credential_dates_and_plan_commit_atomically_without_broadening_guards() {
        let base = std::env::var_os("QB_TEST_USAGE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.sandbox/r18-store-tests")
            });
        fs::create_dir_all(&base).unwrap();
        let root = qb_testkit::fixture::tempdir_in(base).unwrap();
        let mut config = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        std::io::Write::write_all(&mut config, b"[secrets]\nlinux_backend = \"file-0600\"\n")
            .unwrap();
        config.persist(root.path().join("config.toml")).unwrap();
        let store = AccountStore::acquire(root.path()).unwrap();
        let mut account = r18_codex_account();
        let observed = Utc::now() - Duration::hours(3);
        account.token_meta.last_refresh_at = Some(observed);
        account.token_meta.expires_at = Some(Utc::now() + Duration::days(1));
        let first_token = r18_tokens(r18_claims("pro", "2026-11-01T00:00:00Z"));
        let saved = store.save(&account, &first_token, None).unwrap();
        assert_eq!(saved.plan.as_deref(), Some("pro"));
        assert_eq!(saved.plan_observed_at, Some(observed));
        let until = chrono::DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let usage = store
            .update_metadata(&saved.id, |a| {
                a.plan = Some("plus".into());
                a.plan_observed_at = Some(observed + Duration::hours(1));
                assert!(
                    a.subscription
                        .as_mut()
                        .unwrap()
                        .mark_codex_end_checked(until, until)
                );
            })
            .unwrap();
        let changes = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&changes);
        store.set_plan_observer(Arc::new(move |account, previous| {
            output
                .lock()
                .unwrap()
                .push((previous.map(str::to_owned), account.plan.clone()));
        }));
        let mut refresh = usage.clone();
        refresh.token_meta.last_refresh_at = Some(observed + Duration::hours(2));
        let reused = store
            .save_credentials(&refresh, &first_token, refresh.generation)
            .unwrap();
        assert_eq!(reused.plan, usage.plan);
        assert_eq!(reused.plan_observed_at, usage.plan_observed_at);
        assert_eq!(reused.subscription, usage.subscription);
        assert!(changes.lock().unwrap().is_empty());

        let second_token = r18_tokens(r18_claims("pro", "2026-12-01T00:00:00Z"));
        let mut caller = reused.clone();
        caller.token_meta.last_refresh_at = Some(observed + Duration::hours(3));
        let mut forged = caller.clone();
        forged.subscription = None;
        assert!(matches!(
            store.save_credentials(&forged, &second_token, forged.generation),
            Err(StoreError::InvalidData)
        ));
        assert_eq!(store.read(&caller.id).unwrap().account, reused);
        assert!(changes.lock().unwrap().is_empty());
        let changed = store
            .save_credentials(&caller, &second_token, caller.generation)
            .unwrap();
        assert_eq!(changed.plan.as_deref(), Some("pro"));
        assert_eq!(changed.plan_observed_at, caller.token_meta.last_refresh_at);
        assert!(matches!(
            changed.subscription,
            Some(super::super::SubscriptionMetadata::Codex {
                end_plan_checked_for: None,
                ..
            })
        ));
        assert_eq!(store.read(&changed.id).unwrap().account, changed);
        assert_eq!(
            changes.lock().unwrap().as_slice(),
            &[(Some("plus".into()), Some("pro".into()))]
        );
        assert!(matches!(
            store.save_credentials(&caller, &first_token, caller.generation),
            Err(StoreError::GenerationConflict { .. })
        ));
        assert_eq!(changes.lock().unwrap().len(), 1);

        let mut same_plan_claims = r18_claims("pro", "2026-12-01T00:00:00Z");
        same_plan_claims["chatgpt_subscription_last_checked"] =
            serde_json::json!("2026-10-23T00:00:00Z");
        let same_plan_token = r18_tokens(same_plan_claims);
        let mut same_plan = changed.clone();
        same_plan.token_meta.last_refresh_at = Some(observed + Duration::hours(4));
        let same_plan = store
            .save_credentials(&same_plan, &same_plan_token, same_plan.generation)
            .unwrap();
        assert_eq!(
            same_plan.plan_observed_at,
            Some(observed + Duration::hours(4))
        );
        assert_eq!(changes.lock().unwrap().len(), 1);

        // A valid newer provider observation cannot publish through a failed save.
        store.stop_writes();
        let mut failed = same_plan.clone();
        failed.token_meta.last_refresh_at = Some(observed + Duration::hours(5));
        assert!(
            store
                .save_credentials(&failed, &first_token, failed.generation)
                .is_err()
        );
        assert_eq!(store.read(&failed.id).unwrap().account, same_plan);
        assert_eq!(changes.lock().unwrap().len(), 1);
    }

    // No credentials or native secret operations are needed for these failed
    // store transitions. Runtime authority/persistence tests remain integration work.
    fn n5a_hook_store() -> (tempfile::TempDir, AccountStore, Arc<Mutex<Vec<String>>>) {
        let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/n5a-store-fixtures");
        fs::create_dir_all(&sandbox).unwrap();
        let root = qb_testkit::fixture::home_in(sandbox).unwrap();
        let dir = crate::platform::prepare_account_directory(root.path()).unwrap();
        let store = AccountStore {
            dir,
            protector: crypto::account_secret_protector(root.path()).unwrap(),
            gate: Mutex::new(()),
            observer: Mutex::new(None),
            plan_observer: Mutex::new(None),
            pre_mutation: Mutex::new(None),
            selection: Arc::new(selection::SelectionOwner::default()),
            lease: Mutex::new(None),
            policies: Mutex::new(Default::default()),
            codex_speed: Mutex::new(Default::default()),
            pace_revision: AtomicU64::new(0),
            writes_stopped: AtomicBool::new(false),
        };
        // Keep the no-config settings fixtures after native protector setup.
        fs::remove_file(root.path().join("config.toml")).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&events);
        {
            let _gate = store.transaction().unwrap();
            store.set_pre_mutation_hook_unlocked(Arc::new(move |event| {
                output.lock().unwrap().push(format!("{event:?}"));
            }));
        }
        (root, store, events)
    }

    #[test]
    fn n5d_credential_attempt_revokes_before_failed_read_and_represents_writeahead() {
        let (_root, store, events) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        let tokens = Tokens {
            access_token: "synthetic-credential-access".into(),
            refresh_token: "synthetic-credential-refresh".into(),
            id_token: None,
        };
        // The missing record must not skip the typed pre-mutation notification.
        for uncertain in [false, true] {
            let mut candidate = account.clone();
            candidate.token_meta.refresh_uncertain = uncertain;
            assert!(matches!(
                store.save_credentials(&candidate, &tokens, candidate.generation),
                Err(StoreError::GenerationConflict { actual: None, .. })
            ));
        }
        assert!(matches!(
            store.save(&account, &tokens, Some(account.generation)),
            Err(StoreError::GenerationConflict { actual: None, .. })
        ));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert!(events[0].starts_with("CredentialSave"));
        assert!(events[0].contains("refresh_uncertain: false"));
        assert!(events[1].starts_with("CredentialSave"));
        assert!(events[1].contains("refresh_uncertain: true"));
        assert!(events[1].contains(&format!("expected_generation: {}", account.generation)));
        assert!(events[2].starts_with("FullSave"));
    }

    #[test]
    fn n5d_credential_projection_does_not_allow_auth_or_payment_recovery() {
        let before = super::super::health::tests::fixture();
        let now = Utc::now();
        for reason in [
            HealthReason::Auth,
            HealthReason::Payment,
            HealthReason::Quota,
        ] {
            let mut held = before.clone();
            held.health = Health::Cooling {
                reason,
                until: now + Duration::hours(1),
                scope: "account".into(),
            };
            let mut candidate = held.clone();
            candidate.token_meta.last_refresh_at = Some(now);
            candidate.health = Health::Ready;
            assert!(!AccountStore::credential_metadata_matches(
                &held, &candidate
            ));
        }
    }

    #[test]
    fn n5a_prehook_precedes_missing_metadata_and_keeps_native_error() {
        let (_root, store, events) = n5a_hook_store();
        store.set_observer(Arc::new(|_, _| panic!("failed write must not notify")));
        let result = store.update_metadata("cx-000001", |_| panic!("missing account"));
        assert!(matches!(result, Err(StoreError::NotFound)));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].starts_with("Metadata"));
        assert!(events[0].contains("cx-000001"));
        assert!(events[0].contains("Ordinary"));
    }

    #[test]
    fn n5a_settings_and_retire_failures_revoke_before_native_return() {
        let (_root, store, events) = n5a_hook_store();
        assert!(matches!(
            store.update_settings("cx-000001", Some(true), None, |_| panic!("missing account")),
            Err(StoreError::NotFound)
        ));
        assert!(!store.home().join("config.toml").exists());
        store.stop_writes();
        {
            let _gate = store.transaction().unwrap();
            assert!(matches!(
                store.remove_login_record_unlocked("cx-000001"),
                Err(StoreError::LeaseUnavailable)
            ));
        }
        let events = events.lock().unwrap();
        assert!(events[0].starts_with("Settings"));
        assert_eq!(events[1], "Stop");
        assert!(events[2].starts_with("Retire"));
    }

    #[test]
    fn n5a_migration_revokes_both_ids_before_missing_old_failure() {
        let (_root, store, events) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        let _gate = store.transaction().unwrap();
        assert!(matches!(
            store.begin_login_migration("cx-000001", "cx-000002", &account.identity),
            Err(StoreError::NotFound)
        ));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert!(events[0].contains("cx-000001"));
        assert!(events[1].contains("cx-000002"));
        assert!(events.iter().all(|event| event.starts_with("Retire")));
    }

    #[test]
    fn n5a_fullsave_revokes_before_invalid_account_without_encrypting() {
        let (_root, store, events) = n5a_hook_store();
        let mut account = super::super::health::tests::fixture();
        account.schema = 0;
        let tokens = Tokens {
            access_token: "synthetic".into(),
            refresh_token: "synthetic".into(),
            id_token: None,
        };
        assert!(matches!(
            store.save(&account, &tokens, None),
            Err(StoreError::InvalidData)
        ));
        assert_eq!(events.lock().unwrap().len(), 1);
        assert!(events.lock().unwrap()[0].starts_with("FullSave"));
    }

    #[test]
    fn n5a_report_adapter_is_per_call_and_not_a_transaction_exemption() {
        struct Report<'a>(&'a mut bool);
        impl ReportMutation for Report<'_> {
            fn before_store_mutation(&mut self, id: &str) {
                assert_eq!(id, "cx-000001");
                assert!(!*self.0);
                *self.0 = true;
            }
        }
        let (_root, store, events) = n5a_hook_store();
        let _gate = store.transaction().unwrap();
        let mut used = false;
        assert!(matches!(
            store.update_metadata_with_cause_unlocked(
                "cx-000001",
                MetadataCause::UsageReport(&mut Report(&mut used)),
                |_| panic!("missing")
            ),
            Err(StoreError::NotFound)
        ));
        assert!(used);
        assert!(events.lock().unwrap().is_empty());
        assert!(matches!(
            store.update_metadata_with_cause_unlocked(
                "cx-000001",
                MetadataCause::Mutation(MetadataMutation::Release),
                |_| panic!("missing")
            ),
            Err(StoreError::NotFound)
        ));
        assert!(events.lock().unwrap()[0].contains("Release"));
    }

    fn n5a_seed_metadata(store: &AccountStore, account: &Account) {
        // Metadata-only tests never decrypt or use this synthetic placeholder.
        fs::create_dir_all(&store.dir).unwrap();
        let record = Record {
            account: account.clone(),
            secret_dpapi_b64: "synthetic-unused-secret".into(),
            takeover_receipt: None,
        };
        qb_testkit::fixture::write_private(
            store.path(&account.id).unwrap(),
            &serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }

    fn codex_speed_fixture() -> (tempfile::TempDir, AccountStore, Account, Account, Account) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/codex-speed-tests");
        fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = AccountStore::acquire(home.path()).unwrap();
        let first = r18_codex_account();
        let second = super::super::health::tests::fixture();
        let mut claude = second.clone();
        claude.identity = super::super::Identity::Claude {
            account_uuid: "synthetic-speed".into(),
            organization_uuid: None,
            email: claude.email.clone(),
        };
        claude.id = claude.identity.id();
        claude.provider = claude.identity.provider();
        for account in [&first, &second, &claude] {
            n5a_seed_metadata(&store, account);
        }
        (home, store, first, second, claude)
    }

    #[test]
    fn codex_pace_revision_never_waits_and_distinguishes_reads_from_account_writes() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/codex-speed-tests");
        fs::create_dir_all(&base).unwrap();
        let home = qb_testkit::fixture::home_in(base).unwrap();
        let store = AccountStore::acquire(home.path()).unwrap();
        let initial = store.pace_revision().unwrap();
        let account = store
            .save(
                &r18_codex_account(),
                &r18_tokens(serde_json::json!({})),
                None,
            )
            .unwrap();
        let id = account.id.as_str();
        let saved = store.pace_revision().unwrap();
        assert_ne!(saved, initial);
        {
            let _guard = store.transaction().unwrap();
            assert_eq!(store.pace_revision(), None);
        }
        store.list().unwrap();
        store.load(id).unwrap();
        store.tokens(&account).unwrap();
        store.live_settings(None, |_| {}).unwrap();
        store.update_metadata(id, |_| {}).unwrap();
        assert_eq!(store.pace_revision(), Some(saved));

        store.update_metadata(id, |a| a.drain = true).unwrap();
        let drained = store.pace_revision().unwrap();
        assert_ne!(drained, saved);
        store
            .update_reserve_settings(id, None, Some(true), Some(20), None, |a| {
                assert_eq!(store.pace_revision(), None);
                a.allow_credits = true;
                a.reserve_5h = 20;
            })
            .unwrap();
        let protected = store.pace_revision().unwrap();
        assert_ne!(protected, drained);
        store.delete_account(id).unwrap();
        assert_ne!(store.pace_revision().unwrap(), protected);
        store.stop_writes();
        assert_eq!(store.pace_revision(), None);
    }

    #[test]
    fn codex_pace_revision_invalidates_a_live_reapply_even_if_file_bytes_match() {
        let (_home, store, first, _, _) = codex_speed_fixture();
        let original = store.live_settings(None, |_| {}).unwrap();
        let mut patch: crate::settings_live::SettingsPatch = serde_json::from_value(serde_json::json!({
            "revision":original.revision,
            "codex_pace":{"mode":"boost","until":Utc::now().timestamp()+600,"slow_fast":false,"accounts":[first.id]}
        }))
        .unwrap();
        let start = store.pace_revision().unwrap();
        let saved = store.live_settings(Some(&patch), |_| {}).unwrap();
        assert_ne!(store.pace_revision().unwrap(), start);
        store.initialize_codex_pace(&CodexPace::default());
        let before = store.pace_revision().unwrap();
        patch.revision.clone_from(&saved.revision);
        let reapplied = store
            .live_settings(Some(&patch), |_| {
                assert_eq!(store.pace_revision(), None);
            })
            .unwrap();
        assert_eq!(reapplied.revision, saved.revision);
        assert_eq!(store.codex_pace(), saved.codex_pace);
        assert_ne!(store.pace_revision().unwrap(), before);
    }

    #[test]
    fn codex_pace_invalid_account_or_deadline_keeps_both_live_and_disk_settings() {
        use crate::settings_live::{SettingsError, SettingsPatch};
        use serde_json::json;

        let (_home, store, first, _second, claude) = codex_speed_fixture();
        let now = Utc::now().timestamp();
        let until = now + 600;
        let id = first.id.as_str();
        let initial = store.live_settings(None, |_| {}).unwrap();
        for (accounts, end) in [
            (json!([]), until),
            (json!([id, id]), until),
            (json!([id, claude.id]), until),
            (json!([id, "cx-000000"]), until),
            (json!([id]), now),
            (json!([id]), i64::MAX),
        ] {
            let patch: SettingsPatch = serde_json::from_value(json!({
                "revision":initial.revision,
                "codex_pace":{"mode":"balance","until":end,"slow_fast":true,"accounts":accounts},
                "codex_speed":{(id):{"mode":"fast","until":until}}
            }))
            .unwrap();
            assert!(matches!(
                store.live_settings(Some(&patch), |_| panic!()),
                Err(SettingsError::Invalid)
            ));
            assert_eq!(store.codex_pace(), CodexPace::default());
            assert_eq!(store.codex_tier(id, now), None);
            assert_eq!(
                store.live_settings(None, |_| {}).unwrap().revision,
                initial.revision
            );
        }
    }

    #[test]
    fn codex_pace_live_preserves_manual_priority_scope_expiry_and_restart() {
        use crate::{
            config::{CodexPaceMode, Config},
            settings_live::{SettingsError, SettingsPatch},
        };
        use serde_json::json;

        let (home, store, first, second, _claude) = codex_speed_fixture();
        let now = Utc::now().timestamp();
        let id = first.id.as_str();
        let initial = store.live_settings(None, |_| {}).unwrap();
        assert_eq!(initial.codex_pace, CodexPace::default());
        let balance = CodexPace {
            mode: CodexPaceMode::Balance,
            until: now + 600,
            slow_fast: true,
            account_first: true,
            after_goal: false,
            use_reserve: false,
            accounts: vec![first.id.clone()],
        };
        let manual_until = now + 300;
        let enable: SettingsPatch = serde_json::from_value(json!({
            "revision":initial.revision, "codex_pace":balance,
            "codex_speed":{(id):{"mode":"standard","until":manual_until}}
        }))
        .unwrap();
        let saved = store
            .live_settings(Some(&enable), |snapshot| {
                assert_eq!(snapshot.codex_pace, balance);
                assert_eq!(store.codex_pace(), balance);
                assert_eq!(Config::load(home.path()).unwrap().codex_pace, balance);
            })
            .unwrap();
        assert_eq!(
            store.codex_tier_and_pace(id, manual_until - 1),
            (Some("default"), CodexPace::default())
        );
        assert_eq!(
            store.codex_tier_and_pace(id, manual_until),
            (None, balance.clone())
        );
        assert_eq!(
            store.codex_tier_and_pace(id, balance.until),
            (None, CodexPace::default())
        );
        let unrelated = serde_json::from_value(json!({
            "revision":saved.revision, "codex_reset_at":now+60, "theme":"dark"
        }))
        .unwrap();
        let changed = store.live_settings(Some(&unrelated), |_| {}).unwrap();
        assert_eq!(changed.codex_pace, balance);
        assert_eq!(store.codex_pace(), balance);
        drop(store);

        let config = Config::load(home.path()).unwrap();
        let store = AccountStore::acquire(home.path()).unwrap();
        store.initialize_codex_speed(&config.codex_speed);
        // 코어가 재시작한 뒤에는 명시적으로 다시 적용할 때까지 저장값만 남는다.
        assert_eq!(config.codex_pace, balance);
        assert_eq!(
            store.live_settings(None, |_| {}).unwrap().codex_pace,
            balance
        );
        assert_eq!(store.codex_pace(), CodexPace::default());
        assert_eq!(store.codex_tier(id, now), Some("default"));
        let boost = CodexPace {
            mode: CodexPaceMode::Boost,
            until: now + 900,
            slow_fast: false,
            account_first: false,
            after_goal: false,
            use_reserve: false,
            accounts: vec![second.id.clone(), first.id.clone()],
        };
        let edit = serde_json::from_value(json!({
            "revision":changed.revision, "codex_pace":boost
        }))
        .unwrap();
        let boosted = store.live_settings(Some(&edit), |_| {}).unwrap();
        assert_eq!(boosted.codex_pace, boost);
        assert_eq!(store.codex_pace(), boost);
        assert_eq!(store.codex_tier(id, now), None);
        assert_eq!(store.fixed_tier(id, now), Some("default"));
        assert!(matches!(
            store.live_settings(Some(&enable), |_| panic!()),
            Err(SettingsError::Conflict)
        ));
        assert_eq!(store.codex_pace(), boost);
        let clear = serde_json::from_value(json!({
            "revision":boosted.revision, "codex_pace":CodexPace::default()
        }))
        .unwrap();
        let cleared = store.live_settings(Some(&clear), |_| {}).unwrap();
        assert_eq!(cleared.codex_pace, CodexPace::default());
        assert_eq!(store.codex_pace(), CodexPace::default());
        assert_eq!(
            Config::load(home.path()).unwrap().codex_pace,
            CodexPace::default()
        );
        assert_eq!(store.codex_tier(id, now), Some("default"));
        assert_eq!(cleared.codex_reset_at, now + 60);
        store.initialize_codex_pace(&CodexPace {
            until: now,
            ..balance
        });
        assert_eq!(store.codex_pace(), CodexPace::default());
    }

    #[test]
    fn codex_speed_live_is_scoped_expires_and_survives_restart() {
        use crate::settings_live::{SettingsError, SettingsPatch};
        use serde_json::json;

        let (home, store, first, second, claude) = codex_speed_fixture();
        let id = first.id.as_str();
        let now = Utc::now().timestamp();
        let until = now + 600;
        let initial = store.live_settings(None, |_| {}).unwrap();
        assert!(initial.codex_speed.is_empty());
        assert_eq!(store.codex_tier(id, now), None);
        let patch = |revision: &str, speeds| -> SettingsPatch {
            serde_json::from_value(json!({"revision":revision, "codex_speed":speeds})).unwrap()
        };
        let fast = json!({"mode":"fast", "until":until});
        for bad in [
            json!({(id):fast, (claude.id.as_str()):fast}),
            json!({"cx-000000":fast}),
            json!({(id):{"mode":"fast", "until":now}}),
        ] {
            assert!(matches!(
                store.live_settings(Some(&patch(&initial.revision, bad)), |_| panic!()),
                Err(SettingsError::Invalid)
            ));
            assert_eq!(store.codex_tier(id, now), None);
        }
        let enable = patch(&initial.revision, json!({(id):fast}));
        let saved = store
            .live_settings(Some(&enable), |_| {
                assert_eq!(store.codex_tier(id, until - 1), Some("priority"));
            })
            .unwrap();
        assert_eq!(store.codex_tier(id, until), None);
        assert!(store.active_codex_speed(until).is_empty());
        assert_eq!(store.codex_tier(&second.id, now), None);
        assert_eq!(store.codex_tier(&claude.id, now), None);
        assert!(matches!(
            store.live_settings(
                Some(&patch(&initial.revision, json!({(id):null}))),
                |_| panic!()
            ),
            Err(SettingsError::Conflict)
        ));
        let unrelated = serde_json::from_value(json!({
            "revision":saved.revision, "theme":"dark",
            "accounts":{(id):{"spread_threshold":3}}
        }))
        .unwrap();
        let changed = store.live_settings(Some(&unrelated), |_| {}).unwrap();
        assert_eq!(changed.codex_speed, saved.codex_speed);
        assert_eq!(store.codex_tier(id, now), Some("priority"));
        drop(store);

        let config = crate::config::Config::load(home.path()).unwrap();
        let store = AccountStore::acquire(home.path()).unwrap();
        store.initialize_codex_speed(&config.codex_speed);
        assert_eq!(store.codex_tier(id, now), Some("priority"));
        assert_eq!(store.codex_tier(id, until), None);
        let current = store.live_settings(None, |_| {}).unwrap();
        assert_eq!(current.codex_speed, saved.codex_speed);
        let standard = patch(
            &current.revision,
            json!({
                (id):{"mode":"standard", "until":until},
                (second.id.as_str()):fast
            }),
        );
        let forced = store.live_settings(Some(&standard), |_| {}).unwrap();
        assert_eq!(store.codex_tier(id, now), Some("default"));
        assert_eq!(store.codex_tier(id, until), None);
        let clear = patch(&forced.revision, json!({(id):null}));
        let result = store.live_settings(Some(&clear), |_| {}).unwrap();
        assert!(!result.codex_speed.contains_key(id));
        assert_eq!(store.codex_tier(id, now), None);
        assert_eq!(store.codex_tier(&second.id, now), Some("priority"));
        assert_eq!(
            result.codex_speed,
            crate::config::Config::load(home.path())
                .unwrap()
                .codex_speed
        );
    }

    #[test]
    fn n5a_noop_and_stopped_metadata_revoke_without_changing_native_result() {
        let (_root, store, events) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        n5a_seed_metadata(&store, &account);
        assert_eq!(store.update_metadata(&account.id, |_| {}).unwrap(), account);
        assert_eq!(events.lock().unwrap().len(), 1);
        store.stop_writes();
        assert_eq!(
            store
                .update_metadata(&account.id, |_| panic!("stopped closure"))
                .unwrap(),
            account
        );
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[1], "Stop");
        assert!(events[2].starts_with("Metadata"));
        assert_eq!(store.read(&account.id).unwrap().account, account);
    }

    #[test]
    fn n5d_caller_held_expiry_persists_before_return_and_keeps_native_load_semantics() {
        let (_root, store, events) = n5a_hook_store();
        let mut account = super::super::health::tests::fixture();
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until: Utc::now() - Duration::seconds(1),
            scope: "account".into(),
        };
        n5a_seed_metadata(&store, &account);
        let output = events.clone();
        store.set_observer(Arc::new(move |current, _| {
            let mut events = output.lock().unwrap();
            assert!(events.last().unwrap().starts_with("HealthExpiry"));
            assert_eq!(current.health, Health::Ready);
            events.push("PostObserver".into());
        }));
        {
            let _gate = store.transaction().unwrap();
            let expired = store.expire_health_unlocked(&account.id).unwrap();
            assert_eq!(expired.health, Health::Ready);
            assert_eq!(expired.generation, account.generation + 1);
            assert_eq!(store.read(&account.id).unwrap().account, expired);
            assert_eq!(events.lock().unwrap().len(), 2);
            // No expiry transition is synthesized on a subsequent inspection.
            assert_eq!(store.expire_health_unlocked(&account.id).unwrap(), expired);
            assert_eq!(events.lock().unwrap().len(), 2);
        }
        store.stop_writes();
        let current = store.load(&account.id).unwrap();
        let _gate = store.transaction().unwrap();
        assert!(matches!(
            store.expire_health_unlocked(&account.id),
            Err(StoreError::LeaseUnavailable)
        ));
        assert_eq!(store.read(&account.id).unwrap().account, current);
    }

    #[test]
    fn n5d_caller_held_expiry_failure_returns_no_account_after_revocation() {
        let (_root, store, events) = n5a_hook_store();
        let mut account = super::super::health::tests::fixture();
        account.generation = u64::MAX;
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until: Utc::now() - Duration::seconds(1),
            scope: "account".into(),
        };
        n5a_seed_metadata(&store, &account);
        store.set_observer(Arc::new(|_, _| panic!("failed expiry must not publish")));
        let _gate = store.transaction().unwrap();
        assert!(matches!(
            store.expire_health_unlocked(&account.id),
            Err(StoreError::InvalidData)
        ));
        assert_eq!(store.read(&account.id).unwrap().account, account);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].starts_with("HealthExpiry"));
    }

    #[test]
    fn n5a_lazy_expiry_revokes_before_persist_and_post_observer() {
        let (_root, store, events) = n5a_hook_store();
        let mut account = super::super::health::tests::fixture();
        account.health = Health::Cooling {
            reason: HealthReason::Quota,
            until: Utc::now() - Duration::seconds(1),
            scope: "account".into(),
        };
        n5a_seed_metadata(&store, &account);
        let output = events.clone();
        store.set_observer(Arc::new(move |current, _| {
            let mut events = output.lock().unwrap();
            assert!(events.last().unwrap().starts_with("HealthExpiry"));
            assert_eq!(current.health, Health::Ready);
            events.push("PostObserver".into());
        }));
        let loaded = store.load(&account.id).unwrap();
        assert_eq!(loaded.health, Health::Ready);
        assert_eq!(loaded.generation, account.generation + 1);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1], "PostObserver");
    }

    #[test]
    fn new_account_without_config_keeps_reserves_disabled() {
        let (_root, store, _) = n5a_hook_store();
        assert!(!store.home().join("config.toml").exists());
        let account = super::super::health::tests::fixture();
        let tokens = Tokens {
            access_token: "synthetic".into(),
            refresh_token: "synthetic-refresh".into(),
            id_token: None,
        };
        let saved = store.save(&account, &tokens, None).unwrap();
        assert_eq!((saved.reserve_5h, saved.reserve_7d), (0, 0));
    }

    #[test]
    fn new_account_applies_configured_reserves_and_replacement_keeps_them() {
        let (_root, store, _) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        qb_testkit::fixture::write_private(
            store.home().join("config.toml"),
            format!("[accounts.{}]\nreserve_5h=25\nreserve_7d=75\nquota_policy={{soft_5h=true,soft_7d=false,boost_expiry=true,boost_until=0}}\n", account.id).as_bytes(),
        )
        .unwrap();
        let tokens = Tokens {
            access_token: "synthetic".into(),
            refresh_token: "synthetic-refresh".into(),
            id_token: None,
        };
        let saved = store.save(&account, &tokens, None).unwrap();
        assert_eq!((saved.reserve_5h, saved.reserve_7d), (25, 75));
        assert!(
            store.quota_policy(&account.id).soft_5h && store.quota_policy(&account.id).boost_expiry
        );
        let replaced = store.save(&saved, &tokens, Some(saved.generation)).unwrap();
        assert_eq!((replaced.reserve_5h, replaced.reserve_7d), (25, 75));
    }

    #[test]
    fn reserve_settings_persist_patch_independently_and_reject_invalid_values() {
        let (_root, store, _) = n5a_hook_store();
        let mut account = super::super::health::tests::fixture();
        let legacy = serde_json::to_value(&account).unwrap();
        let mut legacy = legacy.as_object().unwrap().clone();
        legacy.remove("reserve_5h");
        legacy.remove("reserve_7d");
        let decoded: Account = serde_json::from_value(serde_json::Value::Object(legacy)).unwrap();
        assert_eq!((decoded.reserve_5h, decoded.reserve_7d), (0, 0));
        account.reserve_7d = 10;
        n5a_seed_metadata(&store, &account);
        let updated = store
            .update_reserve_settings(&account.id, None, None, Some(25), None, |a| {
                a.reserve_5h = 25
            })
            .unwrap();
        assert_eq!((updated.reserve_5h, updated.reserve_7d), (25, 10));
        let config = crate::config::Config::load(store.home()).unwrap();
        assert_eq!(config.accounts[&account.id].reserve_5h, 25);
        let before = fs::read(store.home().join("config.toml")).unwrap();
        assert!(matches!(
            store.update_reserve_settings(&account.id, None, None, None, Some(101), |_| panic!(
                "invalid update"
            )),
            Err(StoreError::InvalidData)
        ));
        assert_eq!(fs::read(store.home().join("config.toml")).unwrap(), before);
        let updated = store
            .update_reserve_settings(&account.id, None, None, Some(0), Some(100), |a| {
                a.reserve_5h = 0;
                a.reserve_7d = 100;
            })
            .unwrap();
        assert_eq!((updated.reserve_5h, updated.reserve_7d), (0, 100));
        assert_eq!(store.load(&account.id).unwrap(), updated);
    }

    #[test]
    fn n5a_settings_metadata_failure_restores_absent_config() {
        let (_root, store, events) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        n5a_seed_metadata(&store, &account);
        let result = store.update_settings(&account.id, None, Some(true), |a| a.schema = 0);
        assert!(matches!(result, Err(StoreError::InvalidData)));
        assert!(!store.home().join("config.toml").exists());
        assert_eq!(store.read(&account.id).unwrap().account, account);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert!(events[0].starts_with("Settings"));
        assert!(events[1].starts_with("Metadata"));
    }

    #[test]
    fn reserve_settings_revision_preserves_other_legacy_values_and_refuses_stale() {
        let (_root, store, events) = n5a_hook_store();
        let mut account = super::super::health::tests::fixture();
        account.reserve_7d = 20;
        account.drain = true;
        n5a_seed_metadata(&store, &account);
        let revision = crate::settings_live::revision(None);
        store
            .update_reserve_settings_revision(
                &account.id,
                None,
                None,
                Some(15),
                None,
                None,
                Some(&revision),
                |a| a.reserve_5h = 15,
            )
            .unwrap();
        let config = crate::config::Config::load(store.home()).unwrap();
        let settings = &config.accounts[&account.id];
        assert_eq!((settings.reserve_5h, settings.reserve_7d), (15, 20));
        assert!(settings.drain);
        let old_events = events.lock().unwrap().len();
        assert!(matches!(
            store.update_reserve_settings_revision(
                &account.id,
                None,
                None,
                Some(99),
                None,
                None,
                Some(&revision),
                |_| panic!("stale mutation")
            ),
            Err(StoreError::SettingsConflict)
        ));
        assert_eq!(events.lock().unwrap().len(), old_events);
        assert_eq!(store.read(&account.id).unwrap().account.reserve_5h, 15);
    }

    #[test]
    fn reserve_settings_metadata_failure_restores_config_before_restart() {
        let (root, store, _) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        n5a_seed_metadata(&store, &account);
        let original = format!(
            "# keep this comment\n[secrets]\nlinux_backend = \"file-0600\"\n[accounts.{}]\nreserve_5h = 0 # five hours\nreserve_7d = 0\n",
            account.id
        );
        qb_testkit::fixture::write_private(store.home().join("config.toml"), original.as_bytes())
            .unwrap();
        let result =
            store.update_reserve_settings(&account.id, None, None, Some(25), Some(75), |a| {
                a.reserve_5h = 25;
                a.reserve_7d = 75;
                a.schema = 0;
            });
        assert!(matches!(result, Err(StoreError::InvalidData)));
        assert_eq!(
            fs::read_to_string(store.home().join("config.toml")).unwrap(),
            original
        );
        drop(store);
        let restarted = AccountStore::acquire(root.path()).unwrap();
        let settings = crate::config::Config::load(root.path()).unwrap();
        let settings = &settings.accounts[&account.id];
        let loaded = restarted
            .update_metadata(&account.id, |a| {
                a.reserve_5h = settings.reserve_5h;
                a.reserve_7d = settings.reserve_7d;
            })
            .unwrap();
        assert_eq!(loaded, account);
    }

    #[test]
    fn reserve_settings_metadata_io_failure_restores_config() {
        let (_root, store, _) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        n5a_seed_metadata(&store, &account);
        let original = format!("[accounts.{}]\nreserve_5h = 0 # keep\n", account.id);
        qb_testkit::fixture::write_private(store.home().join("config.toml"), original.as_bytes())
            .unwrap();
        let path = store.path(&account.id).unwrap();
        let backup = path.with_extension("backup");
        let result = store.update_reserve_settings(&account.id, None, None, Some(25), None, |a| {
            a.reserve_5h = 25;
            // Force the metadata writer's read to fail after config commits.
            fs::rename(&path, &backup).unwrap();
            fs::create_dir(&path).unwrap();
        });
        fs::remove_dir(&path).unwrap();
        fs::rename(&backup, &path).unwrap();
        assert!(matches!(result, Err(StoreError::Io)));
        assert_eq!(
            fs::read_to_string(store.home().join("config.toml")).unwrap(),
            original
        );
        assert_eq!(store.read(&account.id).unwrap().account, account);
    }

    #[test]
    fn reserve_settings_stopped_writes_leave_config_unchanged() {
        for existing_config in [false, true] {
            let (_root, store, _) = n5a_hook_store();
            let account = super::super::health::tests::fixture();
            n5a_seed_metadata(&store, &account);
            let path = store.home().join("config.toml");
            let original = format!("[accounts.{}]\nreserve_5h = 0 # keep\n", account.id);
            if existing_config {
                fs::write(&path, &original).unwrap();
            }
            store.stop_writes();
            assert!(matches!(
                store.update_reserve_settings(&account.id, None, None, Some(25), None, |_| {
                    panic!("stopped writes must not run the update")
                }),
                Err(StoreError::LeaseUnavailable)
            ));
            if existing_config {
                assert_eq!(fs::read_to_string(path).unwrap(), original);
            } else {
                assert!(!path.exists());
            }
            assert_eq!(store.read(&account.id).unwrap().account, account);
        }
    }

    #[test]
    fn n5a_takeover_and_login_wrapper_failures_revoke_before_shared_save() {
        use super::super::takeover::{Journal, SourceProof, Verification};
        let (_root, store, events) = n5a_hook_store();
        let account = super::super::health::tests::fixture();
        n5a_seed_metadata(&store, &account);
        let journal = Journal {
            schema: 0,
            operation: "invalid-synthetic-operation".into(),
            retry_of: None,
            inspect_digest: String::new(),
            provider: account.provider,
            requested_path: store.home().join("synthetic-source/auth.json"),
            source: SourceProof {
                path: store.home().join("synthetic-source/auth.json"),
                volume: 0,
                index: 0,
                modified: Utc::now(),
                sha256: String::new(),
            },
            replace: false,
            keep_source: true,
            destination: store.home().join("synthetic-destination"),
            account: account.clone(),
            expected: None,
            protected_tokens: None,
            retired: false,
            retirement_started: false,
            superseded: false,
            result: None,
        };
        assert!(matches!(
            store.publish_takeover(&journal),
            Err(StoreError::InvalidData)
        ));
        assert!(matches!(
            store.finish_takeover_attempt(
                &account.id,
                "synthetic-operation",
                Verification {
                    ok: false,
                    token_expires_at: None
                },
                None
            ),
            Err(StoreError::InvalidData)
        ));
        // A corrupt synthetic metadata row fails before login reaches shared save.
        fs::write(store.path(&account.id).unwrap(), b"{").unwrap();
        let tokens = Tokens {
            access_token: "synthetic".into(),
            refresh_token: "synthetic".into(),
            id_token: None,
        };
        let _gate = store.transaction().unwrap();
        assert!(matches!(
            store.save_login_unlocked(&account, &tokens, None),
            Err(StoreError::InvalidData)
        ));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|event| event.starts_with("FullSave")));
    }

    #[test]
    fn r1_metadata_and_token_guarded_transitions_expire_before_read() {
        let sandbox = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/hardening-fixtures");
        fs::create_dir_all(&sandbox).unwrap();
        let root = qb_testkit::fixture::home_in(sandbox).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let store = loop {
            match AccountStore::acquire(root.path()) {
                Ok(store) => break store,
                Err(StoreError::LeaseBusy) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("synthetic fixture lease: {error}"),
            }
        };
        let tokens = Tokens {
            access_token: "synthetic-access".into(),
            refresh_token: "synthetic-refresh".into(),
            id_token: None,
        };
        let now = Utc::now();
        for guarded in [false, true] {
            let mut account = super::super::health::tests::fixture();
            account.health = Health::Cooling {
                reason: HealthReason::Auth,
                until: now - Duration::seconds(1),
                scope: "account".into(),
            };
            account.auth_failures = 2;
            let expected = store.read(&account.id).ok().map(|r| r.account.generation);
            account.generation = expected.unwrap_or(0);
            let saved = store.save(&account, &tokens, expected).unwrap();
            let update = |account: &mut Account| {
                assert_eq!(account.health, Health::Ready);
                assert!(account.auth_probe_pending);
                account.apply_health_signal(
                    HealthSignal::Cooling {
                        reason: HealthReason::Permission,
                        until: now + Duration::hours(1),
                        scope: "model:X".into(),
                    },
                    now,
                );
            };
            let updated = if guarded {
                store
                    .update_metadata_for_token(&saved.id, &tokens.access_token, update)
                    .unwrap()
            } else {
                store.update_metadata(&saved.id, update).unwrap()
            };
            assert!(matches!(&updated.health, Health::Cooling { scope, .. } if scope == "model:X"));
            assert_eq!(updated.auth_failures, 2);
            assert_eq!(store.read(&saved.id).unwrap().account, updated);
        }
        let mut account = store
            .read(&super::super::health::tests::fixture().id)
            .unwrap()
            .account;
        account.health = Health::Cooling {
            reason: HealthReason::Auth,
            until: now - Duration::seconds(1),
            scope: "account".into(),
        };
        let saved = store
            .save(&account, &tokens, Some(account.generation))
            .unwrap();
        let updated = store
            .update_metadata_for_token(&saved.id, "synthetic-stale-token", |_| {
                panic!("stale token must suppress callback")
            })
            .unwrap();
        assert_eq!(updated.health, Health::Ready);
        assert!(updated.auth_probe_pending);
        assert_eq!(store.read(&saved.id).unwrap().account, updated);
    }
}

#[cfg(windows)]
#[path = "store/takeover.rs"]
pub(crate) mod takeover;
