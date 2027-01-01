//! Launch metadata belongs to the binding snapshot. No token or account copy is
//! stored here: anchors and aliases address the ordinary authoritative group.
use super::*;

pub(super) const IDLE_SECS: u64 = 24 * 60 * 60;
const KEY_BYTES: usize = 256;
const MODEL_BYTES: usize = 256;
const MODEL_COUNT: usize = 2048;
const MODELS_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(super) struct Activity {
    stamp: std::sync::Weak<std::sync::atomic::AtomicI64>,
    writer: std::sync::Weak<BindingTable>,
}

/// Only known catalogs are present. Absence is not evidence of no entitlement.
pub type LaunchEntitlements = BTreeMap<String, BTreeSet<String>>;

type LaunchAdmission<'a> = dyn Fn(&str, bool, Option<&str>) -> bool + 'a;

#[derive(Clone, Copy, Debug)]
pub struct LaunchRequest<'a> {
    /// Unique nonsecret identifier beginning with `launch:`, never a token.
    pub anchor_key: &'a str,
    /// The actual C8 key, not the dashboard's hashed policy/session ID.
    pub resume_key: Option<&'a str>,
    pub model: Option<&'a str>,
    pub model_is_explicit: bool,
    /// Already resolved, unambiguous account ID. A preference, never a pin.
    pub account_pref: Option<&'a str>,
    pub allow_move_for_model: bool,
}

#[derive(Debug)]
pub struct LaunchPlacement {
    pub canonical_key: String,
    pub account: String,
    /// Use this model for native startup, including implicit resumes.
    pub effective_model: Option<String>,
    pub moves: Vec<MoveEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchInfo {
    pub canonical_key: String,
    pub account: String,
    /// The canonical group has D22 launch metadata, rather than only a legacy binding.
    pub managed: bool,
    pub current_model: Option<String>,
    pub advertised_models: BTreeSet<String>,
}

/// Immutable evidence minted only by the launch owner after explicit consent,
/// an explicit unsupported-or-model-unusable request, inactivity and destination
/// admission checks.
/// Strict authorization consumes its revision with a durable CAS; ordinary
/// dispatch still rechecks authority afterwards. A reason string is not proof.
///
/// Evidence cannot be constructed or altered by a consumer:
/// ```compile_fail
/// use qb_core::bindings::LaunchPolicyMove;
/// fn forge(mut evidence: LaunchPolicyMove) {
///     evidence.account = "another-account".into();
/// }
/// ```
#[derive(Clone, Debug)]
pub struct LaunchPolicyMove {
    key: String,
    previous: String,
    account: String,
    expected_revision: u64,
    model: String,
    at: DateTime<Utc>,
}

impl LaunchPolicyMove {
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn previous(&self) -> &str {
        &self.previous
    }
    pub fn account(&self) -> &str {
        &self.account
    }
    pub fn expected_revision(&self) -> u64 {
        self.expected_revision
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn at(&self) -> DateTime<Utc> {
        self.at
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_context(
        &self,
        key: &str,
        previous: Option<&str>,
        account: &str,
        revision: u64,
        model: Option<&str>,
        at: DateTime<Utc>,
    ) -> std::result::Result<(), LaunchError> {
        if self.key != key
            || previous != Some(self.previous())
            || self.account != account
            || self.previous == self.account
            || self.expected_revision != revision
            || model != Some(self.model())
            || self.at != at
        {
            return Err(LaunchError::PolicyBlocked);
        }
        Ok(())
    }

    // Absent from production: routing tests need malformed/stale CAS inputs.
    #[cfg(test)]
    pub(crate) fn test_fixture(
        key: &str,
        previous: &str,
        account: &str,
        expected_revision: u64,
        model: &str,
        at: DateTime<Utc>,
    ) -> Self {
        Self {
            key: key.into(),
            previous: previous.into(),
            account: account.into(),
            expected_revision,
            model: model.into(),
            at,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    #[error("invalid launch metadata")]
    InvalidMetadata,
    #[error("launch anchor already belongs to another session")]
    AnchorConflict,
    #[error("launch is unknown or expired; relaunch codex-qb")]
    UnknownLaunch,
    #[error("no usable account supports the effective model")]
    NoEligibleAccount,
    #[error("계정의 모델 지원 정보를 확인할 수 없습니다. 잠시 후 다시 실행하세요.")]
    EntitlementsUnknown,
    #[error("이 세션의 계정은 요청한 모델을 지원하지 않습니다.")]
    ModelUnsupported,
    #[error(
        "기존 세션 계정이 요청한 모델을 지원하지 않습니다. 계정 이동에 동의하려면 --account 또는 --move-for-model을 사용하세요."
    )]
    ConsentRequired,
    #[error("session has an active request or socket; retry after it finishes")]
    Busy,
    #[error("launch binding capacity exhausted")]
    Capacity,
    #[error("routing policy did not authorize the launch or move")]
    PolicyBlocked,
    #[error("자동 계정 이동 안전장치가 작동했습니다. 잠시 후 다시 실행하세요.")]
    MoveGuard,
    #[error("binding changed before model metadata could be recorded")]
    BindingChanged,
    #[error("binding writer retired")]
    Retired,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Metadata {
    current_model: Option<String>,
    advertised_models: BTreeSet<String>,
    // Keep the same policy identity/history when the first real key is adopted.
    policy_key: String,
    idle_placement: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Anchor {
    canonical_key: String,
    last_used: DateTime<Utc>,
}

pub(super) struct SelectionPreference<'a> {
    pub account: Option<&'a str>,
    pub coverage: Option<&'a BTreeSet<String>>,
    pub model_move: bool,
}

#[cfg(test)]
pub(super) fn prefer<T>(
    pool: &mut Vec<(&Candidate, T)>,
    preference: Option<&SelectionPreference<'_>>,
) {
    let Some(preference) = preference else { return };
    if let Some(coverage) = preference.coverage
        && pool.iter().any(|(c, _)| coverage.contains(&c.account.id))
    {
        pool.retain(|(c, _)| coverage.contains(&c.account.id));
    }
    if let Some(account) = preference.account
        && pool.iter().any(|(c, _)| c.account.id == account)
    {
        pool.retain(|(c, _)| c.account.id == account);
    }
}

fn identifier(key: &str) -> bool {
    key.len() <= KEY_BYTES
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}
fn is_anchor(key: &str) -> bool {
    key.strip_prefix("launch:").is_some_and(|id| !id.is_empty()) && identifier(key)
}
fn real_key(key: &str) -> bool {
    key.strip_prefix("codex:").is_some_and(|id| !id.is_empty()) && identifier(key)
}
fn valid_model(model: &str) -> bool {
    !model.is_empty() && model.len() <= MODEL_BYTES && !model.chars().any(char::is_control)
}
fn valid_models(models: &BTreeSet<String>) -> bool {
    models.len() <= MODEL_COUNT
        && models.iter().all(|m| valid_model(m))
        && models.iter().map(String::len).sum::<usize>() <= MODELS_BYTES
}

fn json_len<T: Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_vec(value)
        .expect("binding metadata serialization")
        .len()
}
fn metadata_bound(key: &str, metadata: &Metadata) -> usize {
    json_len(key)
        .saturating_add(json_len(metadata))
        .saturating_add(usize::from(metadata.idle_placement))
        .saturating_add(64)
}
fn anchor_bound(key: &str, anchor: &Anchor) -> usize {
    // Fixed timestamp allowance includes Chrono's longest fractional form.
    json_len(key)
        .saturating_add(json_len(&anchor.canonical_key))
        .saturating_add(128)
}
fn aliases_bound(aliases: &BTreeMap<String, String>) -> usize {
    aliases
        .iter()
        .map(|(k, v)| json_len(k) + json_len(v) + 8)
        .sum()
}
fn metadata_weight(
    launches: &BTreeMap<String, Metadata>,
    anchors: &BTreeMap<String, Anchor>,
    aliases: &BTreeMap<String, String>,
) -> usize {
    if launches.is_empty() && anchors.is_empty() && aliases.is_empty() {
        return 0;
    }
    // Field names, object delimiters, and the legacy snapshot envelope.
    launches
        .iter()
        .map(|(k, v)| metadata_bound(k, v))
        .sum::<usize>()
        .saturating_add(
            anchors
                .iter()
                .map(|(k, v)| anchor_bound(k, v))
                .sum::<usize>(),
        )
        .saturating_add(aliases_bound(aliases))
        .saturating_add(128)
}
pub(super) fn snapshot_bound(state: &Snapshot) -> usize {
    state
        .bindings
        .iter()
        .map(|b| binding_bound(&b.key, &b.account))
        .fold(64usize, usize::saturating_add)
        .saturating_add(metadata_weight(
            &state.launches,
            &state.launch_anchors,
            &state.launch_aliases,
        ))
}
pub(super) fn rebuild(d: &mut Data) {
    // rebuild_indexes() has already recomputed the ordinary binding weight.
    d.launch_weight = metadata_weight(&d.launches, &d.launch_anchors, &d.launch_aliases);
    d.snapshot_weight = d.snapshot_weight.saturating_add(d.launch_weight);
    rebuild_retention(d);
}
fn reweight(d: &mut Data) {
    d.snapshot_weight = d.snapshot_weight.saturating_sub(d.launch_weight);
    rebuild(d);
}
fn rebuild_retention(d: &mut Data) {
    d.launch_retention.clear();
    for anchor in d.launch_anchors.values() {
        let last = d
            .launch_retention
            .entry(anchor.canonical_key.clone())
            .or_insert(anchor.last_used);
        *last = (*last).max(anchor.last_used);
    }
}
pub(super) fn retained(d: &Data, key: &str, now: DateTime<Utc>) -> bool {
    d.launch_retention
        .get(key)
        .is_some_and(|last| idle(now, *last) < IDLE_SECS)
}
pub(super) fn idle_placement(d: &Data, key: &str) -> bool {
    d.launches.get(key).is_some_and(|m| m.idle_placement)
}
// Ownership redirects use only launch anchors, never arbitrary request aliases.
// A provisional anchor can be renamed once; an adopted anchor is never redirected.
// prune retains it while either transferred counter is nonzero. No extra runtime
// map or persisted schema is needed, and stale receipts still require their epoch.
pub(super) fn ownership_group<'a>(d: &'a Data, key: &'a str) -> &'a str {
    d.launch_anchors
        .get(key)
        .map_or(key, |a| a.canonical_key.as_str())
}

/// Exact adopted issued-anchor/root/model view. No prefix-based child inference.
pub(super) fn deferred_matches(
    d: &Data,
    root: &str,
    anchor: &str,
    account: &str,
    model: &str,
) -> bool {
    d.groups.get(root).is_some_and(|g| g.account == account)
        && d.launches
            .get(root)
            .is_some_and(|m| m.current_model.as_deref() == Some(model))
        && d.launch_anchors
            .get(anchor)
            .is_some_and(|a| a.canonical_key == root)
}

pub(super) fn policy_key<'a>(d: &'a Data, key: Option<&'a str>) -> Option<&'a str> {
    key.map(|key| {
        d.launches
            .get(group(key))
            .map_or(key, |m| m.policy_key.as_str())
    })
}

/// Exact read-only owner row for the selection input snapshot. Private launch
/// metadata and mutation authority remain inside the launch module.
pub(super) fn selection_metadata(d: &Data, key: &str) -> Option<kernel::selection::LaunchInput> {
    d.launches
        .get(key)
        .map(|metadata| kernel::selection::LaunchInput {
            policy_key: metadata.policy_key.clone(),
            idle_placement: metadata.idle_placement,
        })
}
pub(super) fn touch(d: &mut Data, key: &str, now: DateTime<Utc>) {
    if !d.launch_retention.contains_key(key) {
        return;
    }
    for anchor in d
        .launch_anchors
        .values_mut()
        .filter(|a| a.canonical_key == key)
    {
        anchor.last_used = anchor.last_used.max(now);
    }
    if let Some(last) = d.launch_retention.get_mut(key) {
        *last = (*last).max(now);
    }
    d.changed();
}
pub(super) fn request_started(d: &mut Data, key: &str, now: DateTime<Utc>) {
    if let Some(metadata) = d.launches.get_mut(key).filter(|m| m.idle_placement) {
        metadata.idle_placement = false;
        d.changed();
    }
    touch(d, key, now);
}

pub(super) fn validate(d: &Data) -> Result<()> {
    if d.launches.len() > CAPACITY * 2
        || d.launch_anchors.len() > CAPACITY
        || d.launch_aliases.len() > CAPACITY * 2
    {
        return Err(SnapshotCapacity.into());
    }
    let mut policies = BTreeSet::new();
    for key in d.bindings.keys().filter(|k| k.starts_with("launch:")) {
        if !d.launches.contains_key(key)
            || d.launch_anchors
                .get(key)
                .is_none_or(|a| a.canonical_key != *key)
        {
            bail!("orphaned provisional launch binding");
        }
    }
    for (key, m) in &d.launches {
        if !(real_key(key) || is_anchor(key))
            || !d.bindings.contains_key(key)
            || !(real_key(&m.policy_key) || is_anchor(&m.policy_key))
            || !policies.insert(&m.policy_key)
            || m.current_model.as_deref().is_some_and(|m| !valid_model(m))
            || !valid_models(&m.advertised_models)
        {
            bail!("invalid launch binding metadata");
        }
    }
    for (key, anchor) in &d.launch_anchors {
        if !is_anchor(key)
            || !d.launches.contains_key(&anchor.canonical_key)
            || (d.bindings.contains_key(key) && key != &anchor.canonical_key)
            || (is_anchor(&anchor.canonical_key) && key != &anchor.canonical_key)
        {
            bail!("invalid launch anchor");
        }
    }
    for (key, canonical) in &d.launch_aliases {
        // Flat aliases only: no chains, cycles, binding shadowing, or anchors.
        if !real_key(key)
            || !real_key(canonical)
            || key == canonical
            || d.bindings.contains_key(key)
            || d.launch_aliases.contains_key(canonical)
            || !d.launches.contains_key(canonical)
        {
            bail!("invalid launch alias");
        }
    }
    Ok(())
}

pub(super) fn remove_missing(d: &mut Data) {
    d.launches.retain(|key, _| d.bindings.contains_key(key));
    d.launch_anchors
        .retain(|_, a| d.launches.contains_key(&a.canonical_key));
    d.launch_aliases
        .retain(|_, key| d.launches.contains_key(key));
}
pub(super) fn remove_group(d: &mut Data, key: &str) {
    if d.launches.remove(key).is_some() {
        d.launch_anchors.retain(|_, a| a.canonical_key != key);
        d.launch_aliases.retain(|_, canonical| canonical != key);
        reweight(d);
    }
}
fn discard_group(d: &mut Data, key: &str) {
    if let Some(entry) = unindex_group(d, key) {
        for key in entry.keys {
            if let Some(b) = d.bindings.remove(&key) {
                d.snapshot_weight = d
                    .snapshot_weight
                    .saturating_sub(binding_bound(&b.key, &b.account));
            }
        }
    }
    d.epochs.remove(key);
    d.after_move.remove(key);
    d.overload_marks.remove(key);
    d.last_request_bytes.remove(key);
    d.unknown_cost.remove(key);
    for hits in d.rate_hits.values_mut() {
        hits.remove(key);
    }
    remove_group(d, key);
    d.changed();
}
pub(super) fn prune(d: &mut Data, now: DateTime<Utc>) {
    // A validated pin publishes even while a writer owns mutations/data. Read
    // that activity BEFORE expiry so contention cannot discard the renewal.
    let mut activity_changed = false;
    let anchors = &mut d.launch_anchors;
    d.launch_activity.retain(|anchor, activity| {
        let Some(writer) = activity.writer.upgrade() else {
            return false;
        };
        if writer.writes_stopped.load(Ordering::Acquire) {
            return false;
        }
        let (Some(row), Some(stamp)) = (anchors.get_mut(anchor), activity.stamp.upgrade()) else {
            return false;
        };
        if let Some(at) = DateTime::<Utc>::from_timestamp_millis(stamp.load(Ordering::Acquire))
            && at > row.last_used
        {
            row.last_used = at;
            activity_changed = true;
        }
        true
    });
    if activity_changed {
        rebuild_retention(d);
        d.changed();
    }
    let before = d.launch_anchors.len();
    d.launch_anchors.retain(|_, a| {
        idle(now, a.last_used) < IDLE_SECS
            || d.active.contains_key(&a.canonical_key)
            || d.pins.contains_key(&a.canonical_key)
    });
    if before == d.launch_anchors.len() {
        return;
    }
    reweight(d);
    // Abandoned launches have no request activity and no active-window grace.
    let abandoned: Vec<_> = d
        .launches
        .keys()
        .filter(|k| is_anchor(k) && !d.launch_retention.contains_key(*k) && !protected(d, k))
        .cloned()
        .collect();
    for key in abandoned {
        discard_group(d, &key);
    }
    // D20 charges are conservative placement evidence: adoption/abandonment
    // adds no charge and never rewinds cumulative send tokens. They clear by a
    // strictly newer observation/poll, using the existing bounded deadlines.
    d.changed();
}

fn canonical<'a>(d: &'a Data, key: &'a str) -> Option<&'a str> {
    if d.groups.contains_key(group(key)) {
        return Some(group(key));
    }
    d.launch_aliases
        .get(key)
        .map(String::as_str)
        .or_else(|| d.launch_anchors.get(key).map(|a| a.canonical_key.as_str()))
}
pub(super) fn handover_activity(
    data: &mut Data,
    anchor: &str,
    at: DateTime<Utc>,
) -> std::result::Result<(), LaunchError> {
    if !data.launch_anchors.contains_key(anchor) {
        return Err(LaunchError::UnknownLaunch);
    }
    let current = info(data, anchor)?;
    if !current.managed {
        return Err(LaunchError::UnknownLaunch);
    }
    touch(data, &current.canonical_key, at);
    Ok(())
}

fn info(d: &Data, key: &str) -> std::result::Result<LaunchInfo, LaunchError> {
    let key = canonical(d, key).ok_or(LaunchError::UnknownLaunch)?;
    let group = d.groups.get(key).ok_or(LaunchError::UnknownLaunch)?;
    let metadata = d.launches.get(key);
    Ok(LaunchInfo {
        canonical_key: key.to_owned(),
        account: group.account.clone(),
        managed: d.launches.contains_key(key),
        current_model: metadata.and_then(|m| m.current_model.clone()),
        advertised_models: metadata.map_or_else(BTreeSet::new, |m| m.advertised_models.clone()),
    })
}
fn room(weight: usize) -> std::result::Result<(), LaunchError> {
    if weight as u64 + 64 > SNAPSHOT_MAX_BYTES {
        Err(LaunchError::Capacity)
    } else {
        Ok(())
    }
}

impl BindingTable {
    /// Isolated pipeline regression: hold the actual placement mutation gate.
    #[cfg(test)]
    pub(crate) fn lock_launch_mutations_for_test(&self) -> std::sync::MutexGuard<'_, ()> {
        self.mutations.lock().unwrap()
    }
    /// A launcher heartbeat must not extend a grant detached from its binding.
    /// Contention is transient, never evidence that the anchor was removed.
    pub(crate) fn try_launch_attached(&self, anchor: &str) -> Option<bool> {
        let d = self.data.try_lock().ok()?;
        if self.writes_stopped.load(Ordering::Acquire) {
            return None;
        }
        Some(d.launch_anchors.get(anchor).is_some_and(|row| {
            d.groups.contains_key(&row.canonical_key) && d.launches.contains_key(&row.canonical_key)
        }))
    }

    /// Issue-worker-only registration of a bounded, process-local activity stamp.
    /// A stamp can retain existing identity, never create or authorize one.
    pub(crate) fn bind_launch_activity(
        self: &Arc<Self>,
        anchor: &str,
        stamp: &Arc<std::sync::atomic::AtomicI64>,
    ) {
        let _mutation = self.mutations.lock().unwrap_or_else(|e| e.into_inner());
        if self.writes_stopped.load(Ordering::Acquire) {
            return;
        }
        let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = d
            .launch_anchors
            .get(anchor)
            .map(|a| a.canonical_key.clone())
            && d.groups.contains_key(&key)
            && d.launches.contains_key(&key)
        {
            let anchors: BTreeSet<_> = d.launch_anchors.keys().cloned().collect();
            d.launch_activity
                .retain(|key, activity| anchors.contains(key) && activity.stamp.strong_count() > 0);
            if d.launch_activity.len() < crate::launch_tokens::CAPACITY
                || d.launch_activity.contains_key(anchor)
            {
                d.launch_activity.insert(
                    anchor.to_owned(),
                    Activity {
                        stamp: Arc::downgrade(stamp),
                        writer: Arc::downgrade(self),
                    },
                );
            }
        }
    }
    /// Read-only native cache-hold condition. This cannot admit an operation,
    /// acquire quota proof or authorize dispatch. None means contention/poison;
    /// Some(false) means a definite native refusal. All acquisitions are try-only.
    /// Inspect must be pure: never await, mutate or reacquire these owner locks.
    pub(crate) fn try_native_cache_view(
        &self,
        request: HttpWaitRequest<'_>,
        inspect: impl FnOnce(&crate::routing::Plan) -> bool,
    ) -> Option<bool> {
        let _mutation = self.mutations.try_lock().ok()?;
        let data = self.data.try_lock().ok()?;
        if self.writes_stopped.load(Ordering::Acquire) || !request.operation.can_reply() {
            return Some(false);
        }
        let (Some(key), Some(expected)) = (request.key, request.expected_source) else {
            return Some(false);
        };
        let Some(canonical) = canonical(&data, key) else {
            return Some(false);
        };
        let managed = data.launches.get(canonical);
        let provider = if canonical.starts_with("claude:") {
            Provider::Claude
        } else if canonical.starts_with("codex:")
            || (managed.is_some() && canonical.starts_with("launch:"))
        {
            Provider::Codex
        } else {
            return Some(false);
        };
        if provider != request.provider
            || data
                .groups
                .get(canonical)
                .is_none_or(|group| group.account != expected)
            || managed.is_some_and(|metadata| {
                request.model.is_none() || metadata.current_model.as_deref() != request.model
            })
        {
            return Some(false);
        }
        let Some(policy_key) = policy_key(&data, Some(canonical)) else {
            return Some(false);
        };
        // Data stays locked through policy publication and inspect: a native
        // read-like prune cannot intervene between identity and retention.
        self.policies
            .try_native_cache_plan(policy_key, expected, |plan| {
                self.retained_binding(&data, canonical, Utc::now())
                    .is_some_and(|binding| binding.account == expected)
                    && inspect(plan)
                    && !self.writes_stopped.load(Ordering::Acquire)
                    && request.operation.can_reply()
            })
    }

    #[cfg(test)]
    pub(crate) fn hold_native_cache_data_for_test(
        &self,
        entered: std::sync::mpsc::SyncSender<()>,
        release: std::sync::mpsc::Receiver<()>,
        released: &AtomicBool,
    ) {
        let data = self.data.lock().unwrap();
        entered.try_send(()).unwrap();
        // Bounded safety release makes the blocking-read mutant fail an exact
        // assertion instead of leaking a thread or hanging the test process.
        let _ = release.recv_timeout(Duration::from_secs(5));
        drop(data);
        released.store(true, Ordering::Release);
    }

    /// Relay admission/hold checks must use these wrappers after adoption so
    /// they consult the same durable policy identity as selection and commit.
    pub fn routing_plan(&self, key: Option<&str>) -> crate::routing::Plan {
        let d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        self.policies.plan(policy_key(&d, key))
    }
    pub fn permits_dispatch(&self, key: Option<&str>, account: &str) -> bool {
        let d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        self.policies.permits_dispatch(policy_key(&d, key), account)
    }
    pub fn place_launch(
        &self,
        request: LaunchRequest<'_>,
        candidates: &[Candidate],
        entitlements: &LaunchEntitlements,
        now: DateTime<Utc>,
    ) -> std::result::Result<LaunchPlacement, LaunchError> {
        self.place_launch_with_authorizer(request, candidates, entitlements, now, |_, _| {
            bail!("explicit Strict model-move authorization required")
        })
    }

    pub fn place_launch_with_authorizer(
        &self,
        request: LaunchRequest<'_>,
        candidates: &[Candidate],
        entitlements: &LaunchEntitlements,
        now: DateTime<Utc>,
        authorize: impl FnOnce(&crate::routing::PolicyStore, &LaunchPolicyMove) -> Result<()>,
    ) -> std::result::Result<LaunchPlacement, LaunchError> {
        self.place_launch_for_issue(request, candidates, entitlements, now, None, authorize)
    }

    pub(crate) fn place_launch_for_issue(
        &self,
        request: LaunchRequest<'_>,
        candidates: &[Candidate],
        entitlements: &LaunchEntitlements,
        now: DateTime<Utc>,
        operation: Option<&crate::issue_operation::IssueOperation>,
        authorize: impl FnOnce(&crate::routing::PolicyStore, &LaunchPolicyMove) -> Result<()>,
    ) -> std::result::Result<LaunchPlacement, LaunchError> {
        self.place_launch_for_issue_admitted(
            request,
            candidates,
            MoveObservations::untracked(),
            entitlements,
            now,
            operation,
            None,
            authorize,
        )
    }

    /// The caller retains its account/runtime guards through this call. Admission
    /// runs under the mutation gate, without the data lock, before publication.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn place_launch_for_issue_admitted(
        &self,
        request: LaunchRequest<'_>,
        candidates: &[Candidate],
        observations: MoveObservations,
        entitlements: &LaunchEntitlements,
        now: DateTime<Utc>,
        operation: Option<&crate::issue_operation::IssueOperation>,
        admit: Option<&LaunchAdmission<'_>>,
        authorize: impl FnOnce(&crate::routing::PolicyStore, &LaunchPolicyMove) -> Result<()>,
    ) -> std::result::Result<LaunchPlacement, LaunchError> {
        self.place_launch_for_issue_evidence(
            request,
            candidates,
            candidates,
            observations,
            Vec::new(),
            Vec::new(),
            entitlements,
            None,
            now,
            operation,
            admit,
            authorize,
        )
    }

    /// `owner_menu` is the bound owner's menu when a limit keeps that owner out
    /// of `entitlements`. It never makes the owner a destination; it only lets
    /// an existing conversation reopen where it already is (D45).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn place_launch_for_issue_evidence(
        &self,
        request: LaunchRequest<'_>,
        candidates: &[Candidate],
        sources: &[Candidate],
        observations: MoveObservations,
        store_evidence: Vec<crate::accounts::StoreUnavailableEvidence>,
        runtime_evidence: Vec<crate::account_runtime::RuntimeUnavailableEvidence>,
        entitlements: &LaunchEntitlements,
        owner_menu: Option<&BTreeSet<String>>,
        now: DateTime<Utc>,
        operation: Option<&crate::issue_operation::IssueOperation>,
        admit: Option<&LaunchAdmission<'_>>,
        authorize: impl FnOnce(&crate::routing::PolicyStore, &LaunchPolicyMove) -> Result<()>,
    ) -> std::result::Result<LaunchPlacement, LaunchError> {
        // Retain the single mutation gate through finish and capture's unwind
        // publication. Invalid metadata also waits for this gate so freeze
        // cannot overtake its recorded refusal.
        let _mutation = self.mutations.lock().unwrap_or_else(|e| e.into_inner());
        let capture = decision_tape::Capture::begin(self, || decision_tape::Inputs {
            entry: decision_tape::Entry::Launch,
            at: now,
            provider: Provider::Codex,
            key: Some(decision_tape::compact(request.anchor_key)),
            parent: None,
            model: request.model.map(decision_tape::compact),
            pinned: None,
            request_bytes: 0,
            hold_allowed: false,
            hold_timed_out: false,
            coverage: None,
            root_hint_present: false,
            launch_metadata_valid: Some(
                is_anchor(request.anchor_key)
                    && request.resume_key.is_none_or(real_key)
                    && request.model.is_none_or(valid_model)
                    && (!request.model_is_explicit || request.model.is_some()),
            ),
            launch: Some(decision_tape::LaunchInputs {
                resume: request.resume_key.map(decision_tape::compact),
                model_is_explicit: request.model_is_explicit,
                account_preference: request.account_pref.map(decision_tape::compact),
                allow_move_for_model: request.allow_move_for_model,
                operation_present: operation.is_some(),
                admission_present: admit.is_some(),
                entitlements: entitlements
                    .iter()
                    .map(|(id, models)| {
                        (
                            decision_tape::compact(id),
                            models.iter().map(|m| decision_tape::compact(m)).collect(),
                        )
                    })
                    .collect(),
            }),
        });
        let result = (|| {
            if !is_anchor(request.anchor_key)
                || request.resume_key.is_some_and(|k| !real_key(k))
                || request.model.is_some_and(|m| !valid_model(m))
                || (request.model_is_explicit && request.model.is_none())
            {
                return Err(LaunchError::InvalidMetadata);
            }
            if self.writes_stopped.load(Ordering::Acquire) {
                return Err(LaunchError::Retired);
            }
            let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
            decision_tape::observe_choice(
                self,
                &d,
                Provider::Codex,
                request.resume_key.or(Some(request.anchor_key)),
                request.model,
                candidates,
                now,
            );
            // Refuse revoked, unadmitted placement before even pruning shared data.
            // This observation is not admission; the actual admit seams below and
            // in routing serialize fresh admission with the grant's revoke gate.
            if !decision_tape::check(
                self,
                decision_tape::Check::DispatchAllowed,
                operation.is_some_and(crate::issue_operation::IssueOperation::is_admitted)
                    || crate::boxes::dispatch_allowed(),
            ) {
                return Err(LaunchError::PolicyBlocked);
            }
            // Both binding gates are held; this remains a precommit check.
            if let Some(operation) = operation {
                let checked = operation.check();
                decision_tape::check(self, decision_tape::Check::Operation, checked.is_ok());
                checked.map_err(|_| LaunchError::PolicyBlocked)?;
            }
            self.prune(&mut d, now);
            if let Some(anchor) = d.launch_anchors.get(request.anchor_key) {
                if request
                    .resume_key
                    .is_some_and(|k| canonical(&d, k) != Some(anchor.canonical_key.as_str()))
                {
                    return Err(LaunchError::AnchorConflict);
                }
                let key = anchor.canonical_key.clone();
                let prior = info(&d, &key)?;
                let existing = Self::accepted_in(&d, Some(&key), &prior.account);
                drop(d);
                if !decision_tape::check(
                    self,
                    decision_tape::Check::LaunchAdmission,
                    !admit.is_some_and(|admit| {
                        !admit(&prior.account, existing, prior.current_model.as_deref())
                    }),
                ) {
                    return Err(LaunchError::NoEligibleAccount);
                }
                if let Some(operation) = operation {
                    crate::boxes::admit_operation(operation)
                        .map_err(|_| LaunchError::PolicyBlocked)?;
                }
                let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
                touch(&mut d, &key, now);
                return Ok(LaunchPlacement {
                    canonical_key: key,
                    account: prior.account,
                    effective_model: prior.current_model,
                    moves: Vec::new(),
                });
            }
            if d.launches
                .values()
                .any(|m| m.policy_key == request.anchor_key)
            {
                return Err(LaunchError::AnchorConflict);
            }
            if d.bindings.contains_key(request.anchor_key) || d.launch_anchors.len() >= CAPACITY {
                return Err(LaunchError::Capacity);
            }
            let key = request
                .resume_key
                .and_then(|k| canonical(&d, k))
                .or(request.resume_key)
                .unwrap_or(request.anchor_key)
                .to_owned();
            let policy_key = policy_key(&d, Some(&key)).unwrap().to_owned();
            let plan = self.policies.plan(Some(&policy_key));
            let previous = plan
                .anchor
                .clone()
                .or_else(|| d.groups.get(&key).map(|g| g.account.clone()));
            let old_metadata = d.launches.get(&key).cloned();
            let old_model = old_metadata.as_ref().and_then(|m| m.current_model.clone());
            let mut model = if previous.is_some() && !request.model_is_explicit {
                old_model
                    .clone()
                    .or_else(|| request.model.map(str::to_owned))
            } else {
                request.model.map(str::to_owned).or(old_model.clone())
            };
            let current = previous
                .as_deref()
                .and_then(|id| candidates.iter().find(|c| c.account.id == id));
            let usable = current.is_some_and(|c| {
                effective_account(c, &d, &self.config, old_model.as_deref(), now)
                    .eligible_at(old_model.as_deref(), now)
                    // A protected owner still supplies resume metadata, but cannot
                    // short-circuit destination selection before final admission.
                    && c.account.reserve_eligible_at(c.quota.as_ref(), now)
                    && (!c.account.drain || Self::accepted_in(&d, Some(&key), &c.account.id))
            });
            let mut model_move = false;
            if let (Some(id), Some(model)) = (
                previous.as_deref(),
                request
                    .model
                    .filter(|_| request.model_is_explicit && usable),
            ) {
                let supported = entitlements
                    .get(id)
                    .ok_or(LaunchError::EntitlementsUnknown)?
                    .contains(model)
                    && current.is_none_or(|c| {
                        effective_account(c, &d, &self.config, Some(model), now)
                            .eligible_at(Some(model), now)
                    });
                if !supported {
                    if !request.allow_move_for_model && request.account_pref.is_none() {
                        return Err(LaunchError::ConsentRequired);
                    }
                    model_move = true;
                }
            }
            if usable && !model_move && !request.model_is_explicit && old_model.is_none() {
                // A legacy binding has no proved current model. An incompatible
                // implicit default never turns that into permission to relocate.
                if let (Some(id), Some(default)) = (previous.as_deref(), model.as_deref())
                    && !entitlements.get(id).is_some_and(|s| s.contains(default))
                {
                    model = None;
                }
            }
            for candidate in candidates {
                if let Some(snapshot) = &candidate.quota {
                    d.placements
                        .entry(candidate.account.id.clone())
                        .or_default()
                        .observe(snapshot);
                }
            }
            let filtered: Vec<_> = candidates
                .iter()
                .filter(|c| c.account.provider == Provider::Codex)
                .filter(|c| {
                    model.as_deref().is_none_or(|m| {
                        entitlements
                            .get(&c.account.id)
                            .is_some_and(|s| s.contains(m))
                    })
                })
                .cloned()
                .collect();
            let coverage: BTreeSet<_> = old_metadata.as_ref().map_or_else(BTreeSet::new, |m| {
                entitlements
                    .iter()
                    .filter(|(_, s)| m.advertised_models.is_subset(s))
                    .map(|(id, _)| id.clone())
                    .collect()
            });
            let preference = SelectionPreference {
                account: request.account_pref,
                coverage: previous.as_ref().filter(|_| !model_move).map(|_| &coverage),
                model_move,
            };
            let entitled_targets: BTreeSet<_> = sources
                .iter()
                .filter(|c| {
                    model.as_deref().is_none_or(|m| {
                        entitlements
                            .get(&c.account.id)
                            .is_some_and(|models| models.contains(m))
                    })
                })
                .map(|c| c.account.id.clone())
                .collect();
            let limited_owner_menu = current
                .filter(|c| {
                    request.resume_key.is_some()
                        && !usable
                        && d.groups
                            .get(&key)
                            .is_some_and(|g| g.account == c.account.id)
                        && c.account.only_quota_can_block(
                            model.as_deref(),
                            Self::accepted_in(&d, Some(&key), &c.account.id),
                            now,
                        )
                })
                .and_then(|c| entitlements.get(&c.account.id).or(owner_menu))
                .filter(|menu| {
                    !request.model_is_explicit
                        || model.as_ref().is_some_and(|model| menu.contains(model))
                });
            let mut sole_target = None;
            let (account, reason) = if usable && !model_move {
                (previous.clone().unwrap(), "launch_resume")
            } else {
                let (choice, _, sole) = self.select_with_return_guard(
                    &d,
                    Provider::Codex,
                    Some(&key),
                    None,
                    model.as_deref(),
                    &filtered,
                    sources,
                    Some(&entitled_targets),
                    observations,
                    None,
                    now,
                    false,
                    Some(&preference),
                );
                sole_target = sole;
                match choice {
                    PreviewDecision::Selected { account } => (
                        account,
                        if model_move {
                            "model_choice"
                        } else if previous.is_some() {
                            "forced"
                        } else {
                            "launch_model"
                        },
                    ),
                    // D45: nothing can take the conversation over and only a
                    // limit stops its owner. Reopen it there; its requests then
                    // get the normal limit answer. This is not a placement.
                    _ if limited_owner_menu.is_some() => {
                        if old_model.is_none()
                            && !request.model_is_explicit
                            && model
                                .as_ref()
                                .zip(limited_owner_menu)
                                .is_some_and(|(model, menu)| !menu.contains(model))
                        {
                            model = None;
                        }
                        (previous.clone().unwrap(), "launch_resume")
                    }
                    _ if plan.settings.mode == crate::routing::Mode::Strict && !model_move => {
                        return Err(LaunchError::PolicyBlocked);
                    }
                    _ if model.is_some()
                        && candidates.iter().any(|c| {
                            // An unusable owner's menu was not needed and says
                            // nothing about why no account is left.
                            c.account.provider == Provider::Codex
                                && previous.as_deref() != Some(c.account.id.as_str())
                                && !entitlements.contains_key(&c.account.id)
                        }) =>
                    {
                        return Err(LaunchError::EntitlementsUnknown);
                    }
                    _ => return Err(LaunchError::NoEligibleAccount),
                }
            };
            if previous.as_deref().is_some_and(|id| id != account) && protected(&d, &key) {
                return Err(LaunchError::Busy);
            }
            let metadata = Metadata {
                current_model: model.clone(),
                advertised_models: old_metadata
                    .as_ref()
                    .map_or_else(BTreeSet::new, |m| m.advertised_models.clone()),
                policy_key: policy_key.clone(),
                idle_placement: old_metadata
                    .as_ref()
                    .map_or(!d.groups.contains_key(&key), |m| m.idle_placement),
            };
            let anchor = Anchor {
                canonical_key: key.clone(),
                last_used: now,
            };
            let mut weight = d
                .snapshot_weight
                .saturating_add(if d.launch_weight == 0 { 128 } else { 0 })
                .saturating_sub(old_metadata.as_ref().map_or(0, |m| metadata_bound(&key, m)))
                .saturating_add(metadata_bound(&key, &metadata))
                .saturating_add(anchor_bound(request.anchor_key, &anchor));
            if let Some(entry) = d.groups.get(&key) {
                for key in &entry.keys {
                    weight = weight
                        .saturating_sub(binding_bound(key, &entry.account))
                        .saturating_add(binding_bound(key, &account));
                }
            } else {
                if d.bindings.len() >= CAPACITY * 2 {
                    return Err(LaunchError::Capacity);
                }
                weight = weight.saturating_add(binding_bound(&key, &account));
            }
            room(weight)?;
            let move_source = self.rebind_source(&d, Provider::Codex, Some(&key));
            let budget_source =
                self.rebind_budget_source(&d, Provider::Codex, Some(&key), &account);
            let permit = self
                .prepare_move_with_source(
                    &d,
                    &key,
                    budget_source.as_deref(),
                    &account,
                    budget_source
                        .as_deref()
                        .and_then(|id| sources.iter().find(|c| c.account.id == id)),
                    candidates,
                    sole_target.as_ref(),
                    observations,
                    model.as_deref(),
                    reason,
                    now,
                )
                .map_err(|_| LaunchError::MoveGuard)?;
            let existing = Self::accepted_in(&d, Some(&key), &account);
            // Recheck the selected destination before it can become owner evidence.
            if model_move
                && !filtered.iter().any(|c| {
                    c.account.id == account
                        && effective_account(c, &d, &self.config, model.as_deref(), now)
                            .eligible_at(model.as_deref(), now)
                        && (!c.account.drain || existing)
                })
            {
                return Err(LaunchError::NoEligibleAccount);
            }
            drop(d);
            if !decision_tape::check(
                self,
                decision_tape::Check::LaunchAdmission,
                admit.is_none_or(|admit| admit(&account, existing, model.as_deref())),
            ) {
                return Err(LaunchError::NoEligibleAccount);
            }
            let consent = if model_move {
                Some(LaunchPolicyMove {
                    key: policy_key.clone(),
                    previous: previous.clone().ok_or(LaunchError::PolicyBlocked)?,
                    account: account.clone(),
                    expected_revision: plan.revision,
                    model: model.clone().ok_or(LaunchError::PolicyBlocked)?,
                    at: now,
                })
            } else {
                None
            };
            let admission = DispatchAdmission::ordinary()
                .with_store_evidence(store_evidence)
                .with_runtime_evidence(runtime_evidence);
            let context = rebind::RebindContext {
                provider: Provider::Codex,
                key: Some(&key),
                guard_key: &key,
                from: move_source.as_deref(),
                account: &account,
                parent: None,
                model: model.as_deref(),
                candidates,
                sources,
                pinned: None,
                request_bytes: 0,
                hold_timed_out: false,
                // A launch never waits for a reset (D44).
                hold_allowed: false,
                // A launch has no request pre-poll; keep its earlier rule.
                refreshed: true,
                now,
                label: reason,
            };
            let authority = self.owner_move_reason(&context, &admission, None, consent.as_ref());
            let rebound = self
                .rebind(context, authority, permit, |reason| {
                    if let Some(consent) = &consent {
                        // Validate before the callback: Strict authorization itself advances
                        // the revision. Admission callbacks may have interposed a policy edit.
                        consent.validate_context(
                            &policy_key,
                            previous.as_deref(),
                            &account,
                            self.policies.plan(Some(&policy_key)).revision,
                            model.as_deref(),
                            now,
                        )?;
                        if plan.settings.mode == crate::routing::Mode::Strict {
                            authorize(&self.policies, consent)
                                .map_err(|_| LaunchError::PolicyBlocked)?;
                        }
                        let current = self.policies.plan(Some(&policy_key));
                        let expected_revision =
                            if plan.settings.mode == crate::routing::Mode::Strict {
                                // Exactly one durable authorization, with no intervening edit.
                                if current.settings.mode != crate::routing::Mode::Strict
                                    || current.anchor.as_deref() != Some(account.as_str())
                                {
                                    bail!("launch authorization changed");
                                }
                                plan.revision
                                    .checked_add(1)
                                    .ok_or_else(|| anyhow::anyhow!("launch revision overflow"))?
                            } else {
                                plan.revision
                            };
                        if current.revision != expected_revision {
                            bail!("launch authorization changed");
                        }
                    }
                    self.policies
                        .dispatch_for_issue(
                            Some(&policy_key),
                            &account,
                            previous.as_deref(),
                            reason,
                            now,
                            operation,
                        )
                        .map_err(|_| LaunchError::PolicyBlocked)?;
                    Ok(())
                })
                .map_err(|_| LaunchError::PolicyBlocked)?;
            let rebind::Rebound { data: mut d, moves } = rebound;
            let authority_changed = old_metadata.as_ref().is_none_or(|old| {
                old.current_model != metadata.current_model || old.policy_key != metadata.policy_key
            }) || d
                .launch_anchors
                .get(request.anchor_key)
                .is_none_or(|old| old.canonical_key != key);
            d.launches.insert(key.clone(), metadata);
            d.launch_anchors
                .insert(request.anchor_key.to_owned(), anchor);
            reweight(&mut d);
            d.changed();
            d.defer_count_changes = false;
            d.commit_count_changes();
            if authority_changed {
                self.policies.changed.notify_waiters();
            }
            Ok(LaunchPlacement {
                canonical_key: key,
                account,
                effective_model: model,
                moves,
            })
        })();
        if let Some(capture) = capture {
            capture.finish(decision_tape::launch_outcome(&result));
        }
        result
    }

    /// Call on EVERY managed data request before routing, including unprefixed
    /// existing keys. Bound-key precedence does not depend on token validity.
    /// UnknownLaunch on an unprefixed, unbound request permits legacy routing;
    /// a token-scoped request must instead fail explicitly.
    pub fn resolve_launch(
        &self,
        anchor: Option<&str>,
        request_key: Option<&str>,
        now: DateTime<Utc>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        self.resolve_launch_for_operation(anchor, request_key, now, None)
    }

    pub(crate) fn resolve_launch_for_operation(
        &self,
        anchor: Option<&str>,
        request_key: Option<&str>,
        now: DateTime<Utc>,
        operation: Option<&crate::issue_operation::IssueOperation>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        let _mutation = self.mutations.lock().unwrap_or_else(|e| e.into_inner());
        let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        // Admission checks cancellation/deadline atomically, before even pruning.
        // Once it wins, caller cancellation cannot revoke the required mutation.
        if let Some(operation) = operation {
            crate::boxes::admit_operation(operation).map_err(|_| LaunchError::PolicyBlocked)?;
        }
        self.prune(&mut d, now);
        if let Some(key) = request_key
            .and_then(|k| canonical(&d, k))
            .map(str::to_owned)
        {
            // Only a still-provisional losing launch can be coalesced. An
            // already adopted anchor is never redirected by another bound key.
            if let Some(source) = anchor
                .and_then(|a| d.launch_anchors.get(a))
                .map(|a| a.canonical_key.clone())
            {
                if source != key && is_anchor(&source) && protected(&d, &source) {
                    // The socket still uses its original account's credentials.
                    // Never report a bound winner while a losing owner is live.
                    // Even same-account live merges need a separate epoch/policy
                    // merge protocol; only a fresh-key rename is supported here.
                    return Err(LaunchError::Busy);
                }
                if source != key
                    && is_anchor(&source)
                    && !self.writes_stopped.load(Ordering::Acquire)
                {
                    // Bound routing remains available even if coalescing an
                    // optional provisional handle would exceed metadata caps.
                    if let Err(error) = self.merge_provisional(&mut d, &source, &key)
                        && error != LaunchError::Capacity
                    {
                        return Err(error);
                    }
                }
            }
            touch(&mut d, &key, now);
            return info(&d, &key);
        }
        if self.writes_stopped.load(Ordering::Acquire) {
            return Err(LaunchError::Retired);
        }
        let source = anchor
            .and_then(|a| d.launch_anchors.get(a))
            .map(|a| a.canonical_key.clone())
            .ok_or(LaunchError::UnknownLaunch)?;
        let mut key = source.clone();
        if let Some(request_key) = request_key {
            if !real_key(request_key) {
                return Err(LaunchError::InvalidMetadata);
            }
            if is_anchor(&source) {
                let live = protected(&d, &source);
                // Unbound keys can still have owners through pin/begin_request.
                // Renaming is not a merge with those independent owners either.
                if protected(&d, request_key) {
                    return Err(LaunchError::Busy);
                }
                let mut metadata = d
                    .launches
                    .get(&source)
                    .cloned()
                    .ok_or(LaunchError::UnknownLaunch)?;
                let target_plan = self.policies.plan(Some(request_key));
                let old_plan = self.policies.plan(Some(&metadata.policy_key));
                if target_plan
                    .anchor
                    .as_deref()
                    .is_some_and(|a| a != d.groups[&source].account)
                    || (target_plan.source != "global" && old_plan.source != "global")
                    // Live owners/receipts retain their original policy identity.
                    // A target-specific policy requires reconnect, even if it
                    // currently permits the same account. Idle behavior is unchanged.
                    || (live && target_plan.source != "global")
                {
                    return Err(LaunchError::PolicyBlocked);
                }
                if target_plan.source != "global" {
                    metadata.policy_key = request_key.to_owned();
                }
                let entry = d.groups.get(&source).ok_or(LaunchError::UnknownLaunch)?;
                let weight = d
                    .snapshot_weight
                    .saturating_sub(binding_bound(&source, &entry.account))
                    .saturating_add(binding_bound(request_key, &entry.account))
                    .saturating_sub(metadata_bound(&source, &d.launches[&source]))
                    .saturating_add(metadata_bound(request_key, &metadata))
                    .saturating_add(d.launch_anchors.len().saturating_mul(KEY_BYTES));
                room(weight)?;
                self.rename_move_state(&source, request_key, now)?;
                let mut entry = unindex_group(&mut d, &source).unwrap();
                let mut binding = d
                    .bindings
                    .remove(&source)
                    .ok_or(LaunchError::UnknownLaunch)?;
                d.snapshot_weight = d
                    .snapshot_weight
                    .saturating_sub(binding_bound(&source, &binding.account));
                binding.key = request_key.to_owned();
                d.snapshot_weight = d
                    .snapshot_weight
                    .saturating_add(binding_bound(request_key, &binding.account));
                d.bindings.insert(request_key.to_owned(), binding);
                entry.keys = BTreeSet::from([request_key.to_owned()]);
                d.launches.remove(&source);
                d.launches.insert(request_key.to_owned(), metadata);
                for a in d
                    .launch_anchors
                    .values_mut()
                    .filter(|a| a.canonical_key == source)
                {
                    a.canonical_key = request_key.to_owned();
                }
                if d.after_move.remove(&source) {
                    d.after_move.insert(request_key.to_owned());
                }
                if d.unknown_cost.remove(&source) {
                    d.unknown_cost.insert(request_key.to_owned());
                }
                if let Some(bytes) = d.last_request_bytes.remove(&source) {
                    d.last_request_bytes.insert(request_key.to_owned(), bytes);
                }
                // The mutation gate plus data lock makes this a single rename:
                // no unpinned interval, new placement, or account/policy move.
                // Existing owners keep source and resolve its immutable anchor.
                if let Some(count) = d.active.remove(&source) {
                    *d.active.entry(request_key.to_owned()).or_default() += count;
                }
                if let Some(count) = d.pins.remove(&source) {
                    *d.pins.entry(request_key.to_owned()).or_default() += count;
                }
                if let Some(epoch) = d.epochs.remove(&source) {
                    d.epochs.insert(request_key.to_owned(), epoch);
                }
                d.overload_marks.remove(&source);
                for hits in d.rate_hits.values_mut() {
                    hits.remove(&source);
                }
                index_group(&mut d, request_key.to_owned(), entry);
                reweight(&mut d);
                d.changed();
                self.policies.changed.notify_waiters();
                key = request_key.to_owned();
            } else {
                if d.launch_aliases.len() >= CAPACITY * 2 {
                    return Err(LaunchError::Capacity);
                }
                room(
                    d.snapshot_weight
                        .saturating_add(json_len(request_key) + json_len(&source) + 8),
                )?;
                d.launch_aliases.insert(request_key.to_owned(), source);
                reweight(&mut d);
                d.changed();
                self.policies.changed.notify_waiters();
            }
        }
        touch(&mut d, &key, now);
        info(&d, &key)
    }

    fn merge_provisional(
        &self,
        d: &mut Data,
        source: &str,
        target: &str,
    ) -> std::result::Result<(), LaunchError> {
        let source_metadata = d
            .launches
            .get(source)
            .cloned()
            .ok_or(LaunchError::UnknownLaunch)?;
        let old = d.launches.get(target).cloned();
        let mut metadata = old.clone().unwrap_or(Metadata {
            current_model: None,
            advertised_models: BTreeSet::new(),
            policy_key: target.to_owned(),
            idle_placement: false,
        });
        metadata
            .advertised_models
            .extend(source_metadata.advertised_models);
        if !valid_models(&metadata.advertised_models) {
            return Err(LaunchError::Capacity);
        }
        room(
            d.snapshot_weight
                .saturating_add(metadata_bound(target, &metadata))
                .saturating_sub(old.as_ref().map_or(0, |m| metadata_bound(target, m)))
                .saturating_add(d.launch_anchors.len().saturating_mul(KEY_BYTES)),
        )?;
        // Merge budgets before discarding the provisional name; a new anchor
        // never replenishes the session's damage allowance.
        self.rename_move_state(source, target, Utc::now())?;
        // Remap before discard so the winner keeps every valid losing handle.
        for a in d
            .launch_anchors
            .values_mut()
            .filter(|a| a.canonical_key == source)
        {
            a.canonical_key = target.to_owned();
        }
        discard_group(d, source);
        d.launches.insert(target.to_owned(), metadata);
        reweight(d);
        d.changed();
        self.policies.changed.notify_waiters();
        Ok(())
    }

    /// Advisory read-only snapshot. Final advertised CAS below performs the
    /// existing expiry/prune check before any successful menu publication.
    pub(crate) fn models_launch_snapshot(
        &self,
        request_key: Option<&str>,
        anchor: Option<&str>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        let d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = request_key
            && let Ok(existing) = info(&d, key)
        {
            return Ok(existing);
        }
        info(&d, anchor.ok_or(LaunchError::UnknownLaunch)?)
    }

    pub(crate) fn record_models_advertised_for_operation(
        &self,
        key: &str,
        account: &str,
        models: &BTreeSet<String>,
        now: DateTime<Utc>,
        operation: &crate::issue_operation::IssueOperation,
        admit: &dyn Fn() -> bool,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        if !valid_models(models) {
            return Err(LaunchError::InvalidMetadata);
        }
        self.record_launch_metadata(key, account, now, Some(operation), Some(admit), |m| {
            m.advertised_models.extend(models.iter().cloned())
        })
    }

    /// Read/touch metadata only; never places, moves, reserves, or uses sticky.
    pub fn launch_info(
        &self,
        key: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        self.prune(&mut d, now);
        let result = info(&d, key)?;
        touch(&mut d, &result.canonical_key, now);
        Ok(result)
    }

    /// Account guards reject an observation captured before a concurrent move.
    pub fn record_launch_model(
        &self,
        key: &str,
        account: &str,
        model: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        self.record_launch_model_for_operation(key, account, model, now, None)
    }

    pub(crate) fn record_launch_model_for_operation(
        &self,
        key: &str,
        expected_account: &str,
        model: &str,
        now: DateTime<Utc>,
        operation: Option<&crate::issue_operation::IssueOperation>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        if !valid_model(model) {
            return Err(LaunchError::InvalidMetadata);
        }
        self.record_launch_metadata(key, expected_account, now, operation, None, |m| {
            m.current_model = Some(model.to_owned())
        })
    }
    /// Record only models actually advertised to this session, not a union of
    /// account entitlements. Retaining the union of attached launches makes a
    /// forced destination's whole-catalog preference conservative.
    pub fn record_launch_advertised(
        &self,
        key: &str,
        account: &str,
        models: &BTreeSet<String>,
        now: DateTime<Utc>,
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        if !valid_models(models) {
            return Err(LaunchError::InvalidMetadata);
        }
        self.record_launch_metadata(key, account, now, None, None, |m| {
            m.advertised_models.extend(models.iter().cloned())
        })
    }
    fn record_launch_metadata(
        &self,
        key: &str,
        account: &str,
        now: DateTime<Utc>,
        operation: Option<&crate::issue_operation::IssueOperation>,
        admit: Option<&dyn Fn() -> bool>,
        update: impl FnOnce(&mut Metadata),
    ) -> std::result::Result<LaunchInfo, LaunchError> {
        let _mutation = self.mutations.lock().unwrap_or_else(|e| e.into_inner());
        if self.writes_stopped.load(Ordering::Acquire) {
            return Err(LaunchError::Retired);
        }
        let mut d = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if admit.is_some_and(|admit| !admit()) {
            return Err(LaunchError::PolicyBlocked);
        }
        if let Some(operation) = operation {
            crate::boxes::admit_operation(operation).map_err(|_| LaunchError::PolicyBlocked)?;
        }
        self.prune(&mut d, now);
        let before = info(&d, key)?;
        if before.account != account {
            return Err(LaunchError::BindingChanged);
        }
        let key = before.canonical_key;
        let old = d.launches.get(&key).ok_or(LaunchError::UnknownLaunch)?;
        let mut next = old.clone();
        update(&mut next);
        if !valid_models(&next.advertised_models) {
            return Err(LaunchError::Capacity);
        }
        room(
            d.snapshot_weight
                .saturating_sub(metadata_bound(&key, old))
                .saturating_add(metadata_bound(&key, &next)),
        )?;
        let model_changed = old.current_model != next.current_model;
        d.launches.insert(key.clone(), next);
        reweight(&mut d);
        touch(&mut d, &key, now);
        d.changed();
        if model_changed {
            self.policies.changed.notify_waiters();
        }
        info(&d, &key)
    }
}

#[cfg(test)]
mod r11_active_adoption_tests {
    use super::*;
    use crate::issue_operation::IssueOperation;
    use crate::routing::{Mode, Project, Settings, session_id};
    use chrono::Duration as Delta;
    use serde_json::json;

    const SOURCE: &str = "launch:active-adoption";
    const REAL: &str = "codex:active-adoption";

    fn n5c_cache_request<'a>(operation: &'a IssueOperation, key: &'a str) -> HttpWaitRequest<'a> {
        HttpWaitRequest {
            provider: Provider::Codex,
            key: Some(key),
            model: Some("m1"),
            expected_source: Some("a"),
            operation,
        }
    }

    #[test]
    fn n5c_native_cache_view_rejects_expired_and_capacity_unpruned_rows() {
        let (_home, table, _cs, _es) = fixture(Mode::Recover);
        let operation = IssueOperation::new(tokio::time::Instant::now() + Duration::from_secs(60));
        let key = "codex:synthetic-cache-oldest";
        let now = Utc::now();
        // Native decoder without import/prune deliberately models a row still
        // physically present when a native read-like pruning pass is pending.
        *table.data.lock().unwrap() = super::super::decode(json!({
            "schema": 1,
            "bindings": [{"key": key, "account": "a", "last_used": now - Delta::days(8)}],
        }))
        .unwrap();
        assert!(table.models_launch_snapshot(Some(key), None).is_ok());
        assert_eq!(
            table.try_native_cache_view(n5c_cache_request(&operation, key), |_| true),
            Some(false),
            "native cache view must apply native retention to an expired unpruned row",
        );
        let mut rows = vec![json!({
            "key": key, "account": "a", "last_used": now - Delta::minutes(1),
        })];
        rows.extend((0..CAPACITY).map(|i| {
            json!({
                "key": format!("codex:synthetic-cache-newer-{i:05}"),
                "account": "a", "last_used": now,
            })
        }));
        *table.data.lock().unwrap() = super::super::decode(json!({
            "schema": 1, "bindings": rows,
        }))
        .unwrap();
        assert_eq!(table.data.lock().unwrap().bindings.len(), CAPACITY + 1);
        assert!(table.models_launch_snapshot(Some(key), None).is_ok());
        assert_eq!(
            table.try_native_cache_view(n5c_cache_request(&operation, key), |_| true),
            Some(false),
            "native cache view must apply native retention to a capacity-evictable row",
        );
    }

    #[test]
    fn n5c_native_cache_view_holds_identity_model_retention_through_policy_and_prune() {
        let (_home, table, cs, es) = fixture(Mode::Recover);
        place(&table, &cs, &es);
        table
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        let operation = IssueOperation::new(tokio::time::Instant::now() + Duration::from_secs(60));
        for key in [SOURCE, REAL] {
            assert_eq!(
                table.try_native_cache_view(n5c_cache_request(&operation, key), |plan| {
                    assert!(table.mutations.try_lock().is_err());
                    assert!(
                        table.data.try_lock().is_err(),
                        "pruning must not split the coherent native view"
                    );
                    assert_eq!(plan.settings.mode, Mode::Recover);
                    true
                }),
                Some(true)
            );
        }
        let mut mismatch = n5c_cache_request(&operation, REAL);
        mismatch.model = Some("m2");
        assert_eq!(table.try_native_cache_view(mismatch, |_| true), Some(false));
        // Public native read-like path really prunes; no direct test deletion or
        // policy notification is needed for the next cache view to reject.
        assert!(
            table
                .launch_info(REAL, Utc::now() + Delta::days(8))
                .is_err()
        );
        assert_eq!(
            table.try_native_cache_view(n5c_cache_request(&operation, REAL), |_| true),
            Some(false),
        );
    }

    fn n5a_authority_ready(
        future: std::pin::Pin<&mut impl std::future::Future<Output = ()>>,
    ) -> bool {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(future, &mut context).is_ready()
    }

    #[test]
    fn n5a_authority_wake_model_setter_skips_repeat_advertising_and_rejected_account() {
        let (_root, table, candidates, entitlements) = fixture(Mode::Recover);
        place(&table, &candidates, &entitlements);
        let now = Utc::now();
        let mut first = Box::pin(table.policies.changed.notified());
        let mut second = Box::pin(table.policies.changed.notified());
        first.as_mut().enable();
        second.as_mut().enable();
        table.record_launch_model(SOURCE, "a", "m1", now).unwrap();
        table
            .record_launch_advertised(SOURCE, "a", &BTreeSet::from(["m2".into()]), now)
            .unwrap();
        assert_eq!(
            table.record_launch_model(SOURCE, "b", "m2", now),
            Err(LaunchError::BindingChanged)
        );
        assert!(!n5a_authority_ready(first.as_mut()));
        assert!(!n5a_authority_ready(second.as_mut()));
        let current = table.record_launch_model(SOURCE, "a", "m2", now).unwrap();
        assert_eq!(current.current_model.as_deref(), Some("m2"));
        assert_eq!(
            table.models_launch_snapshot(None, Some(SOURCE)).unwrap(),
            current
        );
        assert!(n5a_authority_ready(first.as_mut()));
        assert!(n5a_authority_ready(second.as_mut()));
    }

    #[test]
    fn n5a_authority_wake_adoption_alias_publish_and_reuse_is_inert() {
        let (_root, table, candidates, entitlements) = fixture(Mode::Recover);
        place(&table, &candidates, &entitlements);
        let now = Utc::now();
        let mut adopted = Box::pin(table.policies.changed.notified());
        adopted.as_mut().enable();
        let current = table.resolve_launch(Some(SOURCE), Some(REAL), now).unwrap();
        assert_eq!(current.canonical_key, REAL);
        {
            let data = table.data.lock().unwrap();
            assert!(!data.groups.contains_key(SOURCE));
            assert_eq!(data.launch_anchors[SOURCE].canonical_key, REAL);
            assert_eq!(data.groups[REAL].account, current.account);
        }
        assert!(n5a_authority_ready(adopted.as_mut()));
        let alias = "codex:authority-wake-alias";
        let mut aliased = Box::pin(table.policies.changed.notified());
        aliased.as_mut().enable();
        assert_eq!(
            table
                .resolve_launch(Some(SOURCE), Some(alias), now)
                .unwrap(),
            current
        );
        assert_eq!(table.data.lock().unwrap().launch_aliases[alias], REAL);
        assert!(n5a_authority_ready(aliased.as_mut()));
        let mut reused = Box::pin(table.policies.changed.notified());
        reused.as_mut().enable();
        table
            .resolve_launch(Some(SOURCE), Some(alias), now)
            .unwrap();
        table.launch_info(alias, now).unwrap();
        assert!(
            !n5a_authority_ready(reused.as_mut()),
            "alias reuse and last-used changes are inert"
        );
    }

    #[test]
    fn n5a_authority_wake_merge_publishes_winner_and_discards_provisional() {
        let (_root, table, candidates, entitlements) = fixture(Mode::Recover);
        place(&table, &candidates, &entitlements);
        let Decision::Selected { account, lease, .. } = table.choose(
            Provider::Codex,
            Some(REAL),
            None,
            Some("m1"),
            &candidates,
            Some("b"),
            0,
        ) else {
            panic!("native winner placement");
        };
        assert_eq!(account, "b");
        lease.dispatched();
        let mut merged = Box::pin(table.policies.changed.notified());
        merged.as_mut().enable();
        let current = table
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        assert_eq!(current.account, "b");
        assert_eq!(current.canonical_key, REAL);
        assert!(current.managed);
        {
            let data = table.data.lock().unwrap();
            assert!(!data.groups.contains_key(SOURCE));
            assert!(!data.launches.contains_key(SOURCE));
            assert_eq!(data.launch_anchors[SOURCE].canonical_key, REAL);
            assert!(data.launches.contains_key(REAL));
        }
        assert!(n5a_authority_ready(merged.as_mut()));
        let mut repeated = Box::pin(table.policies.changed.notified());
        repeated.as_mut().enable();
        table
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        assert!(!n5a_authority_ready(repeated.as_mut()));
    }

    #[test]
    fn n5a_authority_wake_resumed_model_and_new_anchor_publish_without_source_move() {
        let (_root, table, candidates, mut entitlements) = fixture(Mode::Recover);
        entitlements.get_mut("a").unwrap().insert("m2".into());
        place(&table, &candidates, &entitlements);
        table
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        let mut changed = Box::pin(table.policies.changed.notified());
        changed.as_mut().enable();
        // An existing anchor deliberately returns its original metadata.
        // A distinct native launch can resume the same real key with a model.
        let mut resumed = request("launch:authority-wake-model");
        resumed.resume_key = Some(REAL);
        resumed.model = Some("m2");
        let current = table
            .place_launch(resumed, &candidates, &entitlements, Utc::now())
            .unwrap();
        assert_eq!(current.account, "a");
        assert!(current.moves.is_empty());
        assert_eq!(current.effective_model.as_deref(), Some("m2"));
        assert_eq!(
            table
                .launch_info(REAL, Utc::now())
                .unwrap()
                .current_model
                .as_deref(),
            Some("m2")
        );
        assert!(n5a_authority_ready(changed.as_mut()));
        let new_anchor = "launch:authority-wake-resume";
        let mut attached = Box::pin(table.policies.changed.notified());
        attached.as_mut().enable();
        resumed.anchor_key = new_anchor;
        let current = table
            .place_launch(resumed, &candidates, &entitlements, Utc::now())
            .unwrap();
        assert_eq!(current.account, "a");
        assert!(current.moves.is_empty());
        assert_eq!(
            table.data.lock().unwrap().launch_anchors[new_anchor].canonical_key,
            REAL
        );
        assert!(n5a_authority_ready(attached.as_mut()));
        let mut repeated = Box::pin(table.policies.changed.notified());
        repeated.as_mut().enable();
        table
            .place_launch(resumed, &candidates, &entitlements, Utc::now())
            .unwrap();
        assert!(!n5a_authority_ready(repeated.as_mut()));
    }

    fn fixture(
        mode: Mode,
    ) -> (
        tempfile::TempDir,
        Arc<BindingTable>,
        Vec<Candidate>,
        LaunchEntitlements,
    ) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r11-prep/active-adoption-test-runs");
        fs::create_dir_all(&root).unwrap();
        let home = tempfile::Builder::new()
            .prefix("case-")
            .tempdir_in(root.canonicalize().unwrap())
            .unwrap();
        let home = qb_testkit::fixture::prepare_tempdir(home).unwrap();
        let config = RoutingConfig {
            mode: if mode == Mode::Strict {
                Mode::Rebalance
            } else {
                mode
            },
            ..RoutingConfig::default()
        };
        // Strict is a scoped policy; global Strict is deliberately invalid.
        let table = BindingTable::new(home.path(), config).unwrap();
        if mode == Mode::Strict {
            table
                .policies
                .set_session(&session_id(SOURCE), Some(strict()), None, Some("a"))
                .unwrap();
        }
        assert_eq!(table.routing_plan(Some(SOURCE)).settings.mode, mode);
        let mut candidates = Vec::new();
        for id in ["a", "b"] {
            let mut c = super::super::tests::candidate(id, 10.0, 30, 2);
            c.account.provider = Provider::Codex;
            c.account.identity = crate::accounts::Identity::Codex {
                user_id: None,
                account_id: id.into(),
                email: "synthetic@example.invalid".into(),
            };
            candidates.push(c);
        }
        let entitlements = BTreeMap::from([
            ("a".to_owned(), BTreeSet::from(["m1".to_owned()])),
            (
                "b".to_owned(),
                BTreeSet::from(["m1".to_owned(), "m2".to_owned()]),
            ),
        ]);
        (home, table, candidates, entitlements)
    }

    fn request(anchor: &str) -> LaunchRequest<'_> {
        LaunchRequest {
            anchor_key: anchor,
            resume_key: None,
            model: Some("m1"),
            model_is_explicit: true,
            account_pref: Some("a"),
            allow_move_for_model: false,
        }
    }

    #[test]
    fn r13_g_unusable_resume_explicit_model_recovers_without_model_move_consent() {
        for mode in [Mode::Rebalance, Mode::Strict] {
            let (_home, t, mut cs, mut es) = fixture(mode);
            place(&t, &cs, &es);
            t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let now = Utc::now();
            cs[0].account.health = Health::Cooling {
                reason: crate::accounts::HealthReason::Quota,
                until: now + chrono::Duration::hours(4),
                scope: "account".into(),
            };
            // Recovery cannot depend on refreshing the unusable source menu.
            es.remove("a");
            let resumed = LaunchRequest {
                anchor_key: "launch:r13-g-forced-resume",
                resume_key: Some(REAL),
                model: Some("m2"),
                model_is_explicit: true,
                account_pref: None,
                allow_move_for_model: false,
            };
            let placed = t.place_launch(resumed, &cs, &es, now);
            if mode == Mode::Strict {
                assert!(matches!(placed, Err(LaunchError::PolicyBlocked)));
                assert_eq!(t.launch_info(REAL, now).unwrap().account, "a");
            } else {
                let placed = placed.unwrap();
                assert_eq!(placed.account, "b");
                assert_eq!(placed.effective_model.as_deref(), Some("m2"));
                assert_eq!(placed.moves.len(), 1);
                assert_eq!(placed.moves[0].reason, "forced");
                assert!(placed.moves[0].is_placement);
                assert_eq!(t.launch_info(SOURCE, now).unwrap().account, "b");
            }
        }
    }

    #[test]
    fn n6t_current_model_cooling_recovers_without_new_model_consent() {
        for mode in [Mode::Rebalance, Mode::Strict] {
            let (_home, table, mut cs, es) = fixture(mode);
            place(&table, &cs, &es);
            table
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let now = Utc::now();
            cs[0].account.apply_health_signal(
                crate::accounts::HealthSignal::Cooling {
                    reason: crate::accounts::HealthReason::Rate,
                    until: now + Delta::minutes(5),
                    scope: "model:m1".into(),
                },
                now,
            );
            let mut r = request("launch:n6t-current-model-cooling");
            r.resume_key = Some(REAL);
            let result = table.place_launch(r, &cs, &es, now);
            if mode == Mode::Strict {
                assert_eq!(result.unwrap_err(), LaunchError::PolicyBlocked);
                assert_eq!(table.current(Some(REAL)).as_deref(), Some("a"));
            } else {
                let placed = result.unwrap();
                assert_eq!(placed.account, "b");
                assert_eq!(placed.moves[0].reason, "forced");
                assert_eq!(table.current(Some(REAL)).as_deref(), Some("b"));
            }
        }
    }

    #[test]
    fn r13_g_stopped_resume_uses_outside_used_destination_as_last_resort() {
        let (_home, t, mut cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        // D30 amendment 1: a dispatched session leaves for an outside-used
        // account only because its own account cannot serve.
        let lease = t.begin_request(Some(REAL), "a");
        lease.receipt().dispatched();
        drop(lease);
        assert_eq!(t.capacity_source(Some(REAL)).as_deref(), Some("a"));
        cs[0].account.health = Health::Cooling {
            reason: crate::accounts::HealthReason::Quota,
            until: Utc::now() + chrono::Duration::hours(4),
            scope: "account".into(),
        };
        t.set_outside_use("b", true);
        let resumed = LaunchRequest {
            anchor_key: "launch:r13-g-outside-resume",
            resume_key: Some(REAL),
            model: Some("m2"),
            model_is_explicit: true,
            account_pref: None,
            allow_move_for_model: false,
        };
        let placed = t.place_launch(resumed, &cs, &es, Utc::now()).unwrap();
        assert_eq!(placed.account, "b");
        assert_eq!(t.launch_info(REAL, Utc::now()).unwrap().account, "b");
    }

    #[test]
    fn r13_g_valid_launch_pin_renews_binding_before_prune_and_on_completion() {
        for completion in [false, true] {
            let (_home, t, cs, es) = fixture(Mode::Rebalance);
            place(&t, &cs, &es);
            t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let registry = crate::launch_tokens::LaunchTokenRegistry::default();
            let token = registry
                .issue(crate::launch_tokens::LaunchMetadata {
                    binding_anchor_key: SOURCE.into(),
                    advertised_models: BTreeSet::new(),
                })
                .unwrap();
            registry.bind_activity(&token, &t);
            let pin = completion.then(|| registry.get_or_pin(token.expose_secret()).unwrap());
            {
                // Model the binding's start clock aging before the token's
                // completion clock, without manufacturing a new binding.
                let mut d = t.data.lock().unwrap();
                d.launch_anchors.get_mut(SOURCE).unwrap().last_used =
                    Utc::now() - chrono::Duration::days(2);
                rebuild_retention(&mut d);
                // Cross the real native capacity bound with synthetic indexed
                // groups, then exercise the production pruning path below.
                let template = d.bindings[REAL].clone();
                let group_template = d.groups[REAL].clone();
                for index in 0..CAPACITY {
                    let key = format!("codex:r13-g-capacity-{index}");
                    let mut binding = template.clone();
                    binding.key = key.clone();
                    d.snapshot_weight += binding_bound(&binding.key, &binding.account);
                    d.bindings.insert(key.clone(), binding);
                    let mut entry = group_template.clone();
                    entry.keys = BTreeSet::from([key.clone()]);
                    index_group(&mut d, key, entry);
                }
            }
            if completion {
                drop(pin);
            } else {
                drop(registry.get_or_pin(token.expose_secret()).unwrap());
            }
            {
                let mut d = t.data.lock().unwrap();
                assert!(d.bindings.len() > CAPACITY);
                t.prune(&mut d, Utc::now());
                assert!(d.bindings.len() <= CAPACITY);
            }
            let current = t
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            assert_eq!(current.account, "a");
            assert_eq!(current.current_model.as_deref(), Some("m1"));
        }
    }

    #[test]
    fn r13_g_pin_renewal_is_nonblocking_and_cannot_revive_missing_or_retired_authority() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        let registry = crate::launch_tokens::LaunchTokenRegistry::default();
        let token = registry
            .issue(crate::launch_tokens::LaunchMetadata {
                binding_anchor_key: SOURCE.into(),
                advertised_models: BTreeSet::new(),
            })
            .unwrap();
        registry.bind_activity(&token, &t);
        let gate = t.mutations.lock().unwrap();
        // A blocking callback would deadlock this same-thread ownership test.
        drop(registry.get_or_pin(token.expose_secret()).unwrap());
        drop(gate);
        let before = resolution_state(&t);
        t.bind_launch_activity(
            "launch:not-issued",
            &Arc::new(std::sync::atomic::AtomicI64::new(
                Utc::now().timestamp_millis(),
            )),
        );
        assert_eq!(resolution_state(&t), before);
        t.writes_stopped.store(true, Ordering::Release);
        drop(registry.get_or_pin(token.expose_secret()).unwrap());
        {
            let mut d = t.data.lock().unwrap();
            t.prune(&mut d, Utc::now());
            assert!(
                d.launch_activity.is_empty(),
                "retired writer must not consume activity"
            );
        }
        assert_eq!(resolution_state(&t), before);
        t.writes_stopped.store(false, Ordering::Release);
        {
            let mut d = t.data.lock().unwrap();
            discard_group(&mut d, SOURCE);
        }
        drop(registry.get_or_pin(token.expose_secret()).unwrap());
        assert!(matches!(
            t.resolve_launch(Some(SOURCE), None, Utc::now()),
            Err(LaunchError::UnknownLaunch)
        ));
        assert!(matches!(
            registry.get_or_pin(&"x".repeat(43)),
            Err(crate::launch_tokens::LaunchTokenError::Missing)
        ));
    }

    #[test]
    fn r13_g_activity_published_during_binding_contention_survives_next_prune() {
        for completion in [false, true] {
            let (_home, t, cs, es) = fixture(Mode::Rebalance);
            place(&t, &cs, &es);
            t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let registry = crate::launch_tokens::LaunchTokenRegistry::default();
            let token = registry
                .issue(crate::launch_tokens::LaunchMetadata {
                    binding_anchor_key: SOURCE.into(),
                    advertised_models: BTreeSet::new(),
                })
                .unwrap();
            registry.bind_activity(&token, &t);
            let pin = completion.then(|| registry.get_or_pin(token.expose_secret()).unwrap());
            // Deterministically own BOTH locks before activity is published.
            // The writer then immediately prunes with those same locks held.
            let gate = t.mutations.lock().unwrap();
            let mut d = t.data.lock().unwrap();
            let old = Utc::now() - chrono::Duration::days(2);
            d.launch_anchors.get_mut(SOURCE).unwrap().last_used = old;
            rebuild_retention(&mut d);
            d.launch_activity[SOURCE]
                .stamp
                .upgrade()
                .unwrap()
                .store(old.timestamp_millis(), Ordering::Release);
            let acquired = if completion {
                drop(pin);
                None
            } else {
                Some(registry.get_or_pin(token.expose_secret()).unwrap())
            };
            t.prune(&mut d, Utc::now());
            assert!(
                d.launch_anchors.contains_key(SOURCE),
                "contended pin activity must precede expiry"
            );
            assert_eq!(info(&d, SOURCE).unwrap().canonical_key, REAL);
            assert_eq!(info(&d, SOURCE).unwrap().account, "a");
            drop(d);
            drop(gate);
            drop(acquired);
            assert_eq!(
                t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                    .unwrap()
                    .current_model
                    .as_deref(),
                Some("m1")
            );
        }
    }

    fn place(t: &BindingTable, cs: &[Candidate], es: &LaunchEntitlements) {
        assert_eq!(
            t.place_launch(request(SOURCE), cs, es, Utc::now())
                .unwrap()
                .account,
            "a"
        );
    }

    #[test]
    fn n6t_model_consent_actual_launch_binds_exact_context() {
        // Both forms of explicit consent must reach the real Strict CAS.
        for account_consent in [false, true] {
            let (_home, table, cs, es) = fixture(Mode::Strict);
            place(&table, &cs, &es);
            table
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let now = Utc::now();
            let revision = table.routing_plan(Some(SOURCE)).revision;
            let mut r = request("launch:n6t-consented");
            r.resume_key = Some(REAL);
            r.model = Some("m2");
            r.account_pref = account_consent.then_some("b");
            r.allow_move_for_model = !account_consent;
            let mut called = false;
            let placement = table
                .place_launch_with_authorizer(r, &cs, &es, now, |store, proof| {
                    called = true;
                    assert_eq!(proof.key(), SOURCE);
                    assert_eq!(proof.previous(), "a");
                    assert_eq!(proof.account(), "b");
                    assert_eq!(proof.model(), "m2");
                    assert_eq!(proof.expected_revision(), revision);
                    assert_eq!(proof.at(), now);
                    assert!(
                        proof
                            .validate_context(SOURCE, Some("a"), "b", revision, Some("m2"), now)
                            .is_ok()
                    );
                    // Change each transaction coordinate independently, including
                    // absent source/model. No reason string participates in proof.
                    for (key, from, to, rev, model, at) in [
                        ("launch:other", Some("a"), "b", revision, Some("m2"), now),
                        (SOURCE, Some("other"), "b", revision, Some("m2"), now),
                        (SOURCE, None, "b", revision, Some("m2"), now),
                        (SOURCE, Some("a"), "other", revision, Some("m2"), now),
                        (SOURCE, Some("a"), "b", revision + 1, Some("m2"), now),
                        (SOURCE, Some("a"), "b", revision, Some("m1"), now),
                        (SOURCE, Some("a"), "b", revision, None, now),
                        (
                            SOURCE,
                            Some("a"),
                            "b",
                            revision,
                            Some("m2"),
                            now + Delta::nanoseconds(1),
                        ),
                    ] {
                        assert_eq!(
                            proof.validate_context(key, from, to, rev, model, at),
                            Err(LaunchError::PolicyBlocked)
                        );
                    }
                    store.authorize_model_move(proof)
                })
                .unwrap();
            assert!(called);
            assert_eq!(placement.account, "b");
            assert_eq!(placement.effective_model.as_deref(), Some("m2"));
            assert_eq!(table.routing_plan(Some(SOURCE)).revision, revision + 1);
            assert_eq!(table.current(Some(REAL)).as_deref(), Some("b"));
        }
    }

    #[test]
    fn n6t_non_model_or_unconsented_launches_never_expose_evidence() {
        for case in [
            "ordinary",
            "implicit",
            "supported",
            "unconsented",
            "busy",
            "unknown",
            "no_target",
            "ineligible_target",
            "implicit_health_failure",
        ] {
            let (_home, table, mut cs, mut es) = fixture(Mode::Strict);
            // Initial placement is also an ordinary path, even with --account.
            table
                .place_launch_with_authorizer(request(SOURCE), &cs, &es, Utc::now(), |_, _| {
                    panic!("initial placement cannot authorize MODEL")
                })
                .unwrap();
            table
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let mut r = request("launch:n6t-no-evidence");
            r.resume_key = Some(REAL);
            r.model = Some("m2");
            r.account_pref = None;
            r.allow_move_for_model = true;
            let pin = (case == "busy").then(|| table.pin(Some(SOURCE)));
            let expected = match case {
                "ordinary" => {
                    r.model = Some("m1");
                    r.allow_move_for_model = false;
                    None
                }
                "implicit" => {
                    r.model_is_explicit = false;
                    None
                }
                "supported" => {
                    r.model = Some("m1");
                    r.account_pref = Some("b");
                    None
                }
                "unconsented" => {
                    r.allow_move_for_model = false;
                    Some(LaunchError::ConsentRequired)
                }
                "busy" => Some(LaunchError::Busy),
                "unknown" => {
                    es.remove("a");
                    Some(LaunchError::EntitlementsUnknown)
                }
                "no_target" => {
                    es.get_mut("b").unwrap().clear();
                    Some(LaunchError::NoEligibleAccount)
                }
                "ineligible_target" => {
                    cs[1].account.drain = true;
                    Some(LaunchError::NoEligibleAccount)
                }
                "implicit_health_failure" => {
                    r.model = Some("m1");
                    r.model_is_explicit = false;
                    cs[0].account.apply_health_signal(
                        crate::accounts::HealthSignal::Revoked {
                            reason: "synthetic".into(),
                        },
                        Utc::now(),
                    );
                    Some(LaunchError::PolicyBlocked)
                }
                _ => unreachable!(),
            };
            let result = table.place_launch_with_authorizer(r, &cs, &es, Utc::now(), |_, _| {
                panic!("{case} cannot authorize MODEL")
            });
            match expected {
                Some(error) => assert_eq!(result.unwrap_err(), error, "{case}"),
                None => assert_eq!(result.unwrap().account, "a", "{case}"),
            }
            assert_eq!(table.current(Some(REAL)).as_deref(), Some("a"));
            drop(pin);
        }
    }

    #[test]
    fn n6t_denied_admission_never_exposes_evidence() {
        let (_home, table, cs, es) = fixture(Mode::Strict);
        place(&table, &cs, &es);
        table
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        let revision = table.routing_plan(Some(SOURCE)).revision;
        let mut r = request("launch:n6t-admission-denied");
        r.resume_key = Some(REAL);
        r.model = Some("m2");
        r.account_pref = Some("b");
        assert_eq!(
            table
                .place_launch_for_issue_admitted(
                    r,
                    &cs,
                    MoveObservations::untracked(),
                    &es,
                    Utc::now(),
                    None,
                    Some(&|_, _, _| false),
                    |_, _| panic!("denied admission cannot authorize MODEL"),
                )
                .unwrap_err(),
            LaunchError::NoEligibleAccount
        );
        assert_eq!(table.routing_plan(Some(SOURCE)).revision, revision);
        assert_eq!(table.current(Some(REAL)).as_deref(), Some("a"));
    }

    #[test]
    fn n6t_stale_admission_policy_rejects_before_authorizer() {
        let (_home, table, cs, es) = fixture(Mode::Strict);
        place(&table, &cs, &es);
        table
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        let mut r = request("launch:n6t-stale");
        r.resume_key = Some(REAL);
        r.model = Some("m2");
        r.account_pref = Some("b");
        let admit = |_: &str, _: bool, _: Option<&str>| {
            table
                .policies
                .put_project(
                    None,
                    Project {
                        name: "interposed".into(),
                        settings: Settings::default(),
                    },
                )
                .unwrap();
            true
        };
        assert_eq!(
            table
                .place_launch_for_issue_admitted(
                    r,
                    &cs,
                    MoveObservations::untracked(),
                    &es,
                    Utc::now(),
                    None,
                    Some(&admit),
                    |_, _| panic!("stale admission cannot authorize MODEL"),
                )
                .unwrap_err(),
            LaunchError::PolicyBlocked
        );
        assert_eq!(table.current(Some(REAL)).as_deref(), Some("a"));
        assert_eq!(
            table.routing_plan(Some(SOURCE)).anchor.as_deref(),
            Some("a")
        );
    }

    #[test]
    fn n6t_strict_authorizer_requires_exact_revision_bump() {
        for interposed in [false, true] {
            let (_home, table, cs, es) = fixture(Mode::Strict);
            place(&table, &cs, &es);
            table
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let revision = table.routing_plan(Some(SOURCE)).revision;
            let mut r = request("launch:n6t-authorizer");
            r.resume_key = Some(REAL);
            r.model = Some("m2");
            r.account_pref = Some("b");
            let result =
                table.place_launch_with_authorizer(r, &cs, &es, Utc::now(), |store, proof| {
                    if interposed {
                        store.authorize_model_move(proof)?;
                        store.put_project(
                            None,
                            Project {
                                name: "after-cas".into(),
                                settings: Settings::default(),
                            },
                        )?;
                    }
                    Ok(())
                });
            assert_eq!(result.unwrap_err(), LaunchError::PolicyBlocked);
            assert_eq!(table.current(Some(REAL)).as_deref(), Some("a"));
            let current = table.routing_plan(Some(SOURCE));
            // A rejected binding publication must not roll back durable CAS.
            assert_eq!(
                current.anchor.as_deref(),
                Some(if interposed { "b" } else { "a" })
            );
            assert_eq!(current.revision, revision + if interposed { 2 } else { 0 });
        }
    }

    #[test]
    fn n6t_healthy_source_new_model_cooled_requires_and_honors_explicit_consent() {
        // R13.G allows recovery when the current model is unusable. Here the
        // current m1 stays usable, but the explicitly requested m2 is cooled:
        // D22 model-change consent and Strict authorization still apply.
        for consent in ["none", "account", "move_for_model"] {
            let (_home, table, mut cs, mut es) = fixture(Mode::Strict);
            place(&table, &cs, &es);
            table
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            let now = Utc::now();
            cs[0].account.apply_health_signal(
                crate::accounts::HealthSignal::Cooling {
                    reason: crate::accounts::HealthReason::Rate,
                    until: now + Delta::minutes(5),
                    scope: "model:m2".into(),
                },
                now,
            );
            es.get_mut("a").unwrap().insert("m2".into());
            assert!(es["a"].contains("m2"));
            assert!(cs[0].account.eligible_at(Some("m1"), now));
            assert!(cs[0].account.eligible_at(None, now));
            assert!(!cs[0].account.eligible_at(Some("m2"), now));
            let revision = table.routing_plan(Some(SOURCE)).revision;
            let mut r = request("launch:n6t-model-cooled");
            r.resume_key = Some(REAL);
            r.model = Some("m2");
            r.account_pref = (consent == "account").then_some("b");
            r.allow_move_for_model = consent == "move_for_model";
            let mut called = false;
            let result = table.place_launch_with_authorizer(r, &cs, &es, now, |store, proof| {
                called = true;
                assert_eq!(proof.key(), SOURCE);
                assert_eq!(proof.previous(), "a");
                assert_eq!(proof.account(), "b");
                assert_eq!(proof.model(), "m2");
                assert_eq!(proof.expected_revision(), revision);
                store.authorize_model_move(proof)
            });
            if consent == "none" {
                assert_eq!(result.unwrap_err(), LaunchError::ConsentRequired);
                assert!(!called);
                assert_eq!(table.routing_plan(Some(SOURCE)).revision, revision);
                assert_eq!(table.current(Some(REAL)).as_deref(), Some("a"));
            } else {
                assert_eq!(result.unwrap().account, "b");
                assert!(called);
                assert_eq!(table.routing_plan(Some(SOURCE)).revision, revision + 1);
                assert_eq!(table.current(Some(REAL)).as_deref(), Some("b"));
            }
        }
    }

    fn counts(t: &BindingTable, key: &str, active: usize, pins: usize, pending: usize) {
        let d = t.data.lock().unwrap();
        assert_eq!(d.active.get(key).copied().unwrap_or(0), active);
        assert_eq!(d.pins.get(key).copied().unwrap_or(0), pins);
        assert_eq!(d.pending.get("a").copied().unwrap_or(0), pending);
        if key == REAL {
            assert!(!d.active.contains_key(SOURCE));
            assert!(!d.pins.contains_key(SOURCE));
        }
    }

    #[test]
    fn r11_active_adoption_live_pin_first_actual_key_and_old_receipt() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        let pin = t.pin(Some(SOURCE));
        let mut lease = t.begin_request(Some(SOURCE), "a");
        lease.after_move = true;
        lease.defer_after_move();
        let receipt = lease.receipt();
        let pending = t.pending_count("a");
        let policy_before = t.policies.list();
        let placement_before = t.data.lock().unwrap().placements["a"].total;
        let resolved = t
            .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        assert_eq!(resolved.canonical_key, REAL);
        assert_eq!(resolved.account, "a");
        counts(&t, REAL, 1, 1, pending);
        receipt.dispatched();
        {
            let d = t.data.lock().unwrap();
            assert_eq!(d.groups.len(), 1);
            assert_eq!(d.bindings.len(), 1);
            assert_eq!(d.bindings[REAL].accepted, Some(true));
            assert_eq!(d.launches[REAL].policy_key, SOURCE);
            assert_eq!(d.placements["a"].total, placement_before);
            assert!(!d.lru.iter().any(|(_, key)| key == REAL));
            assert!(Arc::ptr_eq(&d.epochs[REAL], &receipt.epoch));
        }
        assert_eq!(t.policies.list(), policy_before);
        drop(lease);
        counts(&t, REAL, 0, 1, 0);
        assert!(t.data.lock().unwrap().after_move.contains(REAL));
        drop(pin);
        counts(&t, REAL, 0, 0, 0);
        let d = t.data.lock().unwrap();
        assert!(d.active.is_empty() && d.pins.is_empty() && d.pending.is_empty());
        assert!(d.lru.iter().any(|(_, key)| key == REAL));
    }

    #[test]
    fn r11_active_adoption_pre_adoption_drops_and_stale_source_reservations() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        let keep_pin = t.pin(Some(SOURCE));
        let gone_pin = t.pin(Some(SOURCE));
        let gone_lease = t.begin_request(Some(SOURCE), "a");
        drop(gone_pin);
        drop(gone_lease);
        counts(&t, SOURCE, 0, 1, 0);
        t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        // A caller that captured the anchor before the rename still reserves
        // the adopted group, rather than resurrecting counters on source.
        let later_pin = t.pin(Some(SOURCE));
        let later_lease = t.begin_request(Some(SOURCE), "a");
        counts(&t, REAL, 1, 2, 1);
        drop(keep_pin);
        counts(&t, REAL, 1, 1, 1);
        drop(later_pin);
        counts(&t, REAL, 1, 0, 1);
        drop(later_lease);
        counts(&t, REAL, 0, 0, 0);
    }

    #[test]
    fn r11_active_adoption_socket_blocks_concurrent_resume_model_move() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        let pin = t.pin(Some(SOURCE));
        t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let worker = {
            let t = t.clone();
            let barrier = barrier.clone();
            let cs = cs.clone();
            let es = es.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let mut r = request("launch:concurrent-resume");
                r.resume_key = Some(REAL);
                r.model = Some("m2");
                r.account_pref = Some("b");
                r.allow_move_for_model = true;
                t.place_launch(r, &cs, &es, Utc::now()).map(|p| p.account)
            })
        };
        barrier.wait();
        assert_eq!(
            t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap()
                .account,
            "a"
        );
        assert_eq!(worker.join().unwrap(), Err(LaunchError::Busy));
        counts(&t, REAL, 0, 1, 0);
        assert_eq!(t.current(Some(REAL)).as_deref(), Some("a"));
        drop(pin);
        let mut r = request("launch:resume-after-close");
        r.resume_key = Some(REAL);
        r.model = Some("m2");
        r.account_pref = Some("b");
        r.allow_move_for_model = true;
        assert_eq!(
            t.place_launch(r, &cs, &es, Utc::now()).unwrap().account,
            "b"
        );
    }

    #[test]
    fn r11_active_adoption_live_bound_winner_is_busy_without_redirect() {
        for target_account in ["a", "b"] {
            let (_home, t, cs, es) = fixture(Mode::Rebalance);
            place(&t, &cs, &es);
            let mut r = request("launch:bound-winner");
            r.resume_key = Some(REAL);
            r.account_pref = Some(target_account);
            // Establish each winner explicitly: a preference cannot bypass D20's cap.
            let target = cs.iter().find(|c| c.account.id == target_account).unwrap();
            assert_eq!(
                t.place_launch(r, std::slice::from_ref(target), &es, Utc::now())
                    .unwrap()
                    .account,
                target_account
            );
            let pin = t.pin(Some(SOURCE));
            let lease = t.begin_request(Some(SOURCE), "a");
            assert_eq!(
                t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now()),
                Err(LaunchError::Busy)
            );
            counts(&t, SOURCE, 1, 1, 1);
            assert_eq!(t.launch_info(SOURCE, Utc::now()).unwrap().account, "a");
            assert_eq!(t.current(Some(REAL)).as_deref(), Some(target_account));
            drop(pin);
            drop(lease);
            counts(&t, SOURCE, 0, 0, 0);
        }
    }

    fn strict() -> Settings {
        Settings {
            mode: Mode::Strict,
            reset_wait_secs: 0,
            on_5h_limit: crate::routing::On5hLimit::Wait,
        }
    }

    #[test]
    fn r11_active_adoption_unbound_target_owners_are_not_merged() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        let source_pin = t.pin(Some(SOURCE));
        let target_pin = t.pin(Some(REAL));
        let target_lease = t.begin_request(Some(REAL), "b");
        assert_eq!(
            t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now()),
            Err(LaunchError::Busy)
        );
        {
            let d = t.data.lock().unwrap();
            assert_eq!(d.pins.get(SOURCE), Some(&1));
            assert_eq!(d.pins.get(REAL), Some(&1));
            assert_eq!(d.active.get(REAL), Some(&1));
            assert_eq!(d.pending.get("b"), Some(&1));
            assert!(!d.bindings.contains_key(REAL));
        }
        drop(target_lease);
        drop(target_pin);
        t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        drop(source_pin);
        let d = t.data.lock().unwrap();
        assert!(d.active.is_empty() && d.pins.is_empty() && d.pending.is_empty());
    }

    #[test]
    fn r11_active_adoption_strict_target_anchor_conflict_is_unchanged() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        t.policies
            .set_session(&session_id(REAL), Some(strict()), None, Some("b"))
            .unwrap();
        let pin = t.pin(Some(SOURCE));
        let before = t.policies.list();
        assert_eq!(
            t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now()),
            Err(LaunchError::PolicyBlocked)
        );
        assert_eq!(t.policies.list(), before);
        counts(&t, SOURCE, 0, 1, 0);
        assert!(!t.data.lock().unwrap().bindings.contains_key(REAL));
        drop(pin);
    }

    #[test]
    fn r11_active_adoption_project_policy_conflicts_and_live_identity_guard() {
        for source_project in [false, true] {
            let (_home, t, cs, es) = fixture(Mode::Rebalance);
            place(&t, &cs, &es);
            let project = t
                .policies
                .put_project(
                    None,
                    Project {
                        name: "adoption".into(),
                        settings: strict(),
                    },
                )
                .unwrap();
            if source_project {
                t.associate_project(SOURCE, &project).unwrap();
            }
            // Same-account target policy must not change a live owner's identity.
            t.policies
                .associate_with_anchor(REAL, &project, Some("a"))
                .unwrap();
            let pin = t.pin(Some(SOURCE));
            let before = t.policies.list();
            assert_eq!(
                t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now()),
                Err(LaunchError::PolicyBlocked)
            );
            counts(&t, SOURCE, 0, 1, 0);
            assert_eq!(t.policies.list(), before);
            assert_eq!(t.data.lock().unwrap().launches[SOURCE].policy_key, SOURCE);
            drop(pin);
        }
    }

    #[test]
    fn r11_active_adoption_strict_identity_history_and_snapshot_reload() {
        let (home, t, cs, es) = fixture(Mode::Strict);
        place(&t, &cs, &es);
        let pin = t.pin(Some(SOURCE));
        let lease = t.begin_request(Some(SOURCE), "a");
        let policy_path = home.path().join("state/routing-policies.json");
        let policy_bytes = fs::read(&policy_path).unwrap();
        let before = t.policies.list();
        t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        lease.dispatched();
        t.record_launch_advertised(REAL, "a", &es["a"], Utc::now())
            .unwrap();
        t.flush().unwrap();
        assert_eq!(fs::read(&policy_path).unwrap(), policy_bytes);
        assert_eq!(t.policies.list(), before);
        // An independent reload does not restore runtime counters, but its
        // persisted anchor and policy key still identify the adopted binding.
        let restored = BindingTable::new(home.path(), RoutingConfig::default()).unwrap();
        let resolved = restored
            .resolve_launch(Some(SOURCE), None, Utc::now())
            .unwrap();
        assert_eq!(resolved.canonical_key, REAL);
        assert_eq!(resolved.account, "a");
        assert_eq!(resolved.advertised_models, es["a"]);
        assert_eq!(resolved.current_model.as_deref(), Some("m1"));
        assert!(restored.permits_dispatch(Some(REAL), "a"));
        assert!(!restored.permits_dispatch(Some(REAL), "b"));
        assert_eq!(
            restored.routing_plan(Some(REAL)).settings.mode,
            Mode::Strict
        );
        counts(&restored, REAL, 0, 0, 0);
        assert_eq!(
            restored.data.lock().unwrap().launches[REAL].policy_key,
            SOURCE
        );
        // The live original still owns its pin/lease after its snapshot.
        counts(&t, REAL, 1, 1, 1);
        drop(pin);
        drop(lease);
        counts(&t, REAL, 0, 0, 0);
    }

    #[test]
    fn r11_active_adoption_gate_orders_drop_and_retains_idle_anchor_while_pinned() {
        let (_home, t, cs, es) = fixture(Mode::Rebalance);
        place(&t, &cs, &es);
        let pin = t.pin(Some(SOURCE));
        t.resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
            .unwrap();
        let gate = t.mutations.lock().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            drop(pin);
            done_tx.send(()).unwrap();
        });
        started_rx.recv().unwrap();
        assert!(done_rx.try_recv().is_err());
        {
            let mut d = t.data.lock().unwrap();
            prune(&mut d, Utc::now() + chrono::Duration::days(2));
            assert_eq!(d.launch_anchors[SOURCE].canonical_key, REAL);
            assert_eq!(d.pins.get(REAL), Some(&1));
        }
        drop(gate);
        done_rx.recv().unwrap();
        worker.join().unwrap();
        counts(&t, REAL, 0, 0, 0);
    }

    fn resolution_state(table: &BindingTable) -> (serde_json::Value, u64) {
        let data = table.data.lock().unwrap();
        (
            serde_json::to_value(super::super::snapshot(&data)).unwrap(),
            data.revision,
        )
    }

    #[test]
    fn r11_resolve_cancelled_or_expired_behind_mutation_gate_preserves_state() {
        for expired in [false, true] {
            let (_home, table, candidates, entitlements) = fixture(Mode::Rebalance);
            let now = Utc::now();
            table
                .place_launch(request(SOURCE), &candidates, &entitlements, now)
                .unwrap();
            // A rejected resolver must not even prune unrelated stale metadata.
            table
                .place_launch(
                    request("launch:stale-operation"),
                    &candidates,
                    &entitlements,
                    now - chrono::Duration::days(2),
                )
                .unwrap();
            let before = resolution_state(&table);
            let policies = table.policies.list();
            let operation = IssueOperation::new(
                tokio::time::Instant::now()
                    + if expired {
                        std::time::Duration::ZERO
                    } else {
                        std::time::Duration::from_secs(3600)
                    },
            );
            let caller = operation.caller_guard();
            let held = table.mutations.lock().unwrap();
            let ready = Arc::new(std::sync::Barrier::new(2));
            let task = {
                let table = table.clone();
                let operation = operation.clone();
                let ready = ready.clone();
                std::thread::spawn(move || {
                    ready.wait();
                    table.resolve_launch_for_operation(
                        Some(SOURCE),
                        Some(REAL),
                        now + chrono::Duration::seconds(1),
                        Some(&operation),
                    )
                })
            };
            ready.wait();
            if expired {
                caller.disarm();
            } else {
                drop(caller);
            }
            drop(held);
            assert_eq!(task.join().unwrap(), Err(LaunchError::PolicyBlocked));
            assert_eq!(resolution_state(&table), before);
            assert_eq!(table.policies.list(), policies);
        }
    }

    #[test]
    fn r11_resolve_admission_survives_caller_cancel_without_reversing_ownership() {
        let (_home, table, candidates, mut entitlements) = fixture(Mode::Strict);
        entitlements.get_mut("a").unwrap().insert("m2".into());
        let now = Utc::now();
        table
            .place_launch(request(SOURCE), &candidates, &entitlements, now)
            .unwrap();
        let pin = table.pin(Some(SOURCE));
        let lease = table.begin_request(Some(SOURCE), "a");
        let policies = table.policies.list();
        let placements = table.data.lock().unwrap().placements["a"].total;
        let operation =
            IssueOperation::new(tokio::time::Instant::now() + std::time::Duration::from_secs(3600));
        let caller = operation.caller_guard();
        let resolved = table
            .resolve_launch_for_operation(Some(SOURCE), Some(REAL), now, Some(&operation))
            .unwrap();
        assert!(resolved.managed);
        assert_eq!(resolved.canonical_key, REAL);
        drop(caller);
        assert!(!operation.can_reply());
        assert!(operation.check().is_ok());
        let alias = table
            .resolve_launch_for_operation(
                Some(SOURCE),
                Some("codex:operation-alias"),
                now + chrono::Duration::seconds(1),
                Some(&operation),
            )
            .unwrap();
        assert_eq!(alias.canonical_key, REAL);
        let updated = table
            .record_launch_model_for_operation(
                REAL,
                "a",
                "m2",
                now + chrono::Duration::seconds(2),
                Some(&operation),
            )
            .unwrap();
        assert_eq!(updated.current_model.as_deref(), Some("m2"));
        assert!(updated.managed);
        assert_eq!(
            table.record_launch_model_for_operation(REAL, "b", "m1", now, Some(&operation)),
            Err(LaunchError::BindingChanged)
        );
        assert_eq!(
            table.data.lock().unwrap().launches[REAL]
                .current_model
                .as_deref(),
            Some("m2")
        );
        assert_eq!(table.policies.list(), policies);
        assert_eq!(table.data.lock().unwrap().placements["a"].total, placements);
        assert_eq!(table.data.lock().unwrap().launches[REAL].policy_key, SOURCE);
        lease.dispatched();
        counts(&table, REAL, 1, 1, 1);
        drop(lease);
        drop(pin);
        counts(&table, REAL, 0, 0, 0);
    }

    #[test]
    fn r11_resolve_bound_key_precedes_anchor_and_distinguishes_managed_from_legacy() {
        let (_home, table, candidates, entitlements) = fixture(Mode::Rebalance);
        let now = Utc::now();
        let mut implicit = request(SOURCE);
        implicit.model = None;
        implicit.model_is_explicit = false;
        table
            .place_launch(implicit, &candidates, &entitlements, now)
            .unwrap();
        table.resolve_launch(Some(SOURCE), Some(REAL), now).unwrap();
        let legacy = "codex:ordinary-operation";
        match table.choose(
            Provider::Codex,
            Some(legacy),
            None,
            None,
            &candidates,
            Some("a"),
            1,
        ) {
            Decision::Selected { account, lease, .. } => {
                assert_eq!(account, "a");
                lease.dispatched();
            }
            other => panic!("{other:?}"),
        }
        for (key, managed) in [(REAL, true), (legacy, false)] {
            for anchor in [
                None,
                Some("invalid-anchor"),
                Some("launch:missing-operation"),
            ] {
                let operation = IssueOperation::new(
                    tokio::time::Instant::now() + std::time::Duration::from_secs(3600),
                );
                let _caller = operation.caller_guard();
                let resolved = table
                    .resolve_launch_for_operation(anchor, Some(key), now, Some(&operation))
                    .unwrap();
                assert_eq!(resolved.canonical_key, key);
                assert_eq!(resolved.account, "a");
                assert_eq!(resolved.managed, managed);
                assert!(resolved.current_model.is_none());
                assert!(resolved.advertised_models.is_empty());
                assert_eq!(
                    table.data.lock().unwrap().launches.contains_key(key),
                    managed
                );
            }
        }
        assert_eq!(
            table.resolve_launch(None, Some("codex:unknown-operation"), now),
            Err(LaunchError::UnknownLaunch)
        );
    }

    #[test]
    fn r11_model_write_cancelled_or_expired_behind_mutation_gate_preserves_model() {
        for expired in [false, true] {
            let (_home, table, candidates, entitlements) = fixture(Mode::Rebalance);
            let now = Utc::now();
            table
                .place_launch(request(SOURCE), &candidates, &entitlements, now)
                .unwrap();
            let before = resolution_state(&table);
            let policies = table.policies.list();
            let operation = IssueOperation::new(
                tokio::time::Instant::now()
                    + if expired {
                        std::time::Duration::ZERO
                    } else {
                        std::time::Duration::from_secs(3600)
                    },
            );
            let caller = operation.caller_guard();
            let held = table.mutations.lock().unwrap();
            let ready = Arc::new(std::sync::Barrier::new(2));
            let task = {
                let table = table.clone();
                let operation = operation.clone();
                let ready = ready.clone();
                std::thread::spawn(move || {
                    ready.wait();
                    table.record_launch_model_for_operation(
                        SOURCE,
                        "a",
                        "m2",
                        now + chrono::Duration::seconds(1),
                        Some(&operation),
                    )
                })
            };
            ready.wait();
            if expired {
                caller.disarm();
            } else {
                drop(caller);
            }
            drop(held);
            assert_eq!(task.join().unwrap(), Err(LaunchError::PolicyBlocked));
            assert_eq!(resolution_state(&table), before);
            assert_eq!(
                table.data.lock().unwrap().launches[SOURCE]
                    .current_model
                    .as_deref(),
                Some("m1")
            );
            assert_eq!(table.policies.list(), policies);
        }
    }
    #[test]
    fn r13_h_managed_return_uses_entitlement_filtered_full_sources() {
        for alternative_entitled in [false, true] {
            let (_home, table, mut cs, mut es) = fixture(Mode::Recover);
            place(&table, &cs, &es);
            table
                .resolve_launch(Some(SOURCE), Some(REAL), Utc::now())
                .unwrap();
            // First move with the existing owner-bound pin fixture.
            let pins = crate::debug_pin::DebugPins::default();
            pins.set(Provider::Codex, Some(REAL.into()), "b".into());
            let pin = pins.selection(Provider::Codex, Some(REAL)).unwrap();
            let now = Utc::now();
            let initial = table.choose_with_hold_at_admitted_proof(
                Provider::Codex,
                Some(REAL),
                None,
                Some("m1"),
                &cs,
                &cs,
                MoveObservations::same(MoveObservation::before_collection()),
                Some("b"),
                100,
                false,
                false,
                now,
                None,
                |_| Some(DispatchAdmission::ordinary().with_pin(Some(pin))),
            );
            match initial {
                Decision::Selected { account, lease, .. } => {
                    assert_eq!(account, "b");
                    lease.dispatched();
                    drop(lease);
                }
                other => panic!("initial move: {other:?}"),
            }
            cs[1].account.user_state = UserState::Paused;
            let mut third = cs[0].clone();
            third.account.id = "c".into();
            cs.push(third);
            es.insert(
                "c".into(),
                if alternative_entitled {
                    BTreeSet::from(["m1".into()])
                } else {
                    BTreeSet::from(["m2".into()])
                },
            );
            let resume = LaunchRequest {
                anchor_key: "launch:r13-h-resume",
                resume_key: Some(REAL),
                account_pref: None,
                ..request(SOURCE)
            };
            let placed = table
                .place_launch_for_issue_admitted(
                    resume,
                    &cs,
                    MoveObservations::same(MoveObservation::before_collection()),
                    &es,
                    now,
                    None,
                    None,
                    |_, _| Ok(()),
                )
                .unwrap();
            assert_eq!(placed.account, if alternative_entitled { "c" } else { "a" });
            assert_eq!(
                placed.moves[0].reason,
                if alternative_entitled {
                    "forced"
                } else {
                    "ping_pong_return_forced_by_unusable_source"
                }
            );
        }
    }
}

#[cfg(test)]
mod issue_operation_binding_tests {
    use super::*;
    use crate::issue_operation::IssueOperation;
    use std::sync::{Arc, Barrier};

    #[test]
    fn cancellation_behind_actual_binding_gate_prevents_placement() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r11-operation-tests");
        std::fs::create_dir_all(&root).unwrap();
        let dir = qb_testkit::fixture::tempdir_in(root).unwrap();
        let table = BindingTable::new(dir.path(), crate::config::RoutingConfig::default()).unwrap();
        let operation =
            IssueOperation::new(tokio::time::Instant::now() + std::time::Duration::from_secs(3600));
        let caller = operation.caller_guard();
        let ready = Arc::new(Barrier::new(2));
        let held = table.mutations.lock().unwrap();
        let task = {
            let table = table.clone();
            let operation = operation.clone();
            let ready = ready.clone();
            std::thread::spawn(move || {
                ready.wait();
                table.place_launch_for_issue(
                    LaunchRequest {
                        anchor_key: "launch:operation-cancel",
                        resume_key: None,
                        model: Some("m"),
                        model_is_explicit: true,
                        account_pref: None,
                        allow_move_for_model: false,
                    },
                    &[],
                    &LaunchEntitlements::new(),
                    chrono::Utc::now(),
                    Some(&operation),
                    |_, _| panic!("cancelled placement must not authorize"),
                )
            })
        };
        ready.wait();
        drop(caller);
        drop(held);
        assert!(matches!(
            task.join().unwrap(),
            Err(LaunchError::PolicyBlocked)
        ));
        let data = table.data.lock().unwrap();
        assert!(data.launches.is_empty());
        assert!(data.launch_anchors.is_empty());
        assert!(data.bindings.is_empty());
    }
}
