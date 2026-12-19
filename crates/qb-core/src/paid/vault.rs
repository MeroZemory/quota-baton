use chrono::{Datelike, Local, TimeZone, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const FIVE_HOURS: i64 = 5 * 60 * 60;
const SEVEN_DAYS: i64 = 7 * 24 * 60 * 60;
const MAX_STATE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum PaidError {
    #[error("paid API key storage unavailable")]
    Unavailable,
    #[error("paid API key storage is invalid")]
    InvalidState,
    #[error("exactly one Claude API key is required")]
    InvalidKey,
    #[error("OAuth and administrator credentials are not API keys")]
    UnsupportedKey,
    #[error("invalid paid API key label")]
    InvalidLabel,
    #[error("API key is already registered as {0}")]
    Duplicate(String),
    #[error("paid API key not found")]
    NotFound,
    #[error("a verified organization is required")]
    OrganizationRequired,
    #[error("paid API key organization changed")]
    OrganizationChanged,
    #[error("all spending caps must be positive and expiry must be in the future")]
    InvalidCaps,
    #[error("paid API key or organization is quarantined")]
    Quarantined,
    #[error("organization is not quarantined")]
    NotQuarantined,
    #[error("quarantine cannot be lifted because the last request charge is uncertain")]
    RecoveryUncertain,
    #[error("a paid request is pending")]
    Pending,
    #[error("consent required to change an active organization budget")]
    ConsentRequired,
    #[error("settings changed, refresh before saving")]
    Stale,
    #[error("API key verification failed (HTTP {0})")]
    Verification(u16),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PaidCaps {
    pub daily: u64,
    pub total: Option<u64>,
    pub per_session: Option<u64>,
    pub per_request: Option<u64>,
    pub rolling_5h: Option<u64>,
    pub rolling_7d: Option<u64>,
    pub expires_at: Option<i64>,
}

impl PaidCaps {
    pub fn valid(self, now: i64) -> bool {
        self.daily > 0
            && [
                self.total,
                self.per_session,
                self.per_request,
                self.rolling_5h,
                self.rolling_7d,
            ]
            .into_iter()
            .flatten()
            .all(|cap| cap > 0)
            && self.expires_at.is_none_or(|expiry| expiry > now)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PaidKeyView {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub organization: Option<String>,
    pub quarantined: bool,
    pub caps: Option<PaidCaps>,
    pub total_spent: u64,
    pub daily_spent: u64,
    pub rolling_5h_spent: u64,
    pub rolling_7d_spent: u64,
    pub in_flight: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Key {
    id: String,
    label: String,
    fingerprint: String,
    encrypted: String,
    organization: Option<String>,
    enabled: bool,
    caps: Option<PaidCaps>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Charge {
    key_id: String,
    organization: String,
    session: String,
    at: i64,
    start_day: i32,
    end_day: i32,
    amount: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema: u32,
    keys: Vec<Key>,
    charges: Vec<Charge>,
    // A pending reservation is already included in charges. A crash cannot
    // erase that spend. The flight lock distinguishes a live request from an
    // orphan, and the orphan's organization is quarantined before reuse.
    pending: Option<usize>,
    quarantined_organizations: Vec<String>,
    latest_time: i64,
    latest_day: i32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema: 2,
            keys: Vec::new(),
            charges: Vec::new(),
            pending: None,
            quarantined_organizations: Vec::new(),
            latest_time: 0,
            latest_day: 0,
        }
    }
}

impl State {
    fn now(&self) -> i64 {
        Utc::now().timestamp().max(self.latest_time)
    }

    fn day(&self, now: i64) -> i32 {
        local_day(now).max(self.latest_day)
    }

    fn quarantined(&self, key: &Key) -> bool {
        key.organization
            .as_ref()
            .is_some_and(|org| self.quarantined_organizations.contains(org))
    }

    fn eligible(&self, key: &Key, now: i64) -> bool {
        key.enabled
            && key.organization.is_some()
            && !self.quarantined(key)
            && key.caps.is_some_and(|caps| caps.valid(now))
    }

    fn spend(&self, filter: impl Fn(&Charge) -> bool) -> u64 {
        self.charges
            .iter()
            .filter(|charge| filter(charge))
            .fold(0u64, |sum, charge| sum.saturating_add(charge.amount))
    }

    fn total_spent(&self, key: &Key) -> u64 {
        self.spend(|charge| key.organization.as_ref() == Some(&charge.organization))
    }

    fn daily_spent(&self, key: &Key, now: i64) -> u64 {
        let day = self.day(now);
        self.charges
            .iter()
            .enumerate()
            .filter(|(index, charge)| {
                key.organization.as_ref() == Some(&charge.organization)
                    && day >= charge.start_day
                    && (day <= charge.end_day || self.pending == Some(*index))
            })
            .fold(0u64, |sum, (_, charge)| sum.saturating_add(charge.amount))
    }

    fn rolling_spent(&self, key: &Key, now: i64, window: i64) -> u64 {
        self.spend(|charge| charge.key_id == key.id && charge.at > now.saturating_sub(window))
    }

    fn fits(&self, key: &Key, now: i64, session: &str, amount: u64) -> bool {
        if !self.eligible(key, now) || amount == 0 {
            return false;
        }
        let Some(caps) = key.caps else {
            return false;
        };
        let within = |spent: u64, cap: Option<u64>| {
            cap.is_none_or(|cap| spent.checked_add(amount).is_some_and(|sum| sum <= cap))
        };
        // Daily and total ceilings belong to the organization. Honor the
        // smallest declared ceiling, including keys disabled after spending.
        let org_caps = self
            .keys
            .iter()
            .filter(|other| other.organization == key.organization)
            .filter_map(|other| other.caps);
        let daily_cap = org_caps.clone().map(|caps| caps.daily).min();
        let total_cap = org_caps.filter_map(|caps| caps.total).min();
        within(0, caps.per_request)
            && within(self.daily_spent(key, now), daily_cap)
            && within(self.total_spent(key), total_cap)
            && within(self.rolling_spent(key, now, FIVE_HOURS), caps.rolling_5h)
            && within(self.rolling_spent(key, now, SEVEN_DAYS), caps.rolling_7d)
            && within(
                self.spend(|charge| charge.key_id == key.id && charge.session == session),
                caps.per_session,
            )
    }

    fn view(&self, key: &Key) -> PaidKeyView {
        let now = self.now();
        PaidKeyView {
            id: key.id.clone(),
            label: key.label.clone(),
            enabled: key.enabled,
            organization: key.organization.clone(),
            quarantined: self.quarantined(key),
            caps: key.caps,
            total_spent: self.total_spent(key),
            daily_spent: self.daily_spent(key, now),
            rolling_5h_spent: self.rolling_spent(key, now, FIVE_HOURS),
            rolling_7d_spent: self.rolling_spent(key, now, SEVEN_DAYS),
            in_flight: self
                .pending
                .is_some_and(|index| self.charges[index].key_id == key.id),
        }
    }

    fn quarantine(&mut self, org: String) {
        if !self.quarantined_organizations.contains(&org) {
            self.quarantined_organizations.push(org);
        }
    }

    fn recover_orphan(&mut self) -> bool {
        let Some(index) = self.pending.take() else {
            return false;
        };
        let now = self.now();
        self.charges[index].at = now;
        self.charges[index].end_day = self.day(now);
        self.latest_day = self.day(now);
        self.latest_time = now;
        self.quarantine(self.charges[index].organization.clone());
        true
    }

    fn validate(&self) -> Result<(), PaidError> {
        if self.schema != 2
            || self
                .pending
                .is_some_and(|index| index >= self.charges.len())
        {
            return Err(PaidError::InvalidState);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct PaidVault {
    dir: PathBuf,
}

pub struct PaidCandidate {
    key_id: String,
    secret: Zeroizing<String>,
}

impl PaidCandidate {
    pub fn key_id(&self) -> &str {
        &self.key_id
    }
    pub fn secret(&self) -> &str {
        self.secret.as_str()
    }
}

pub struct PaidReservation {
    vault: PaidVault,
    candidate: PaidCandidate,
    index: usize,
    // Retained until finish or drop. Even two core processes cannot send
    // simultaneous paid requests. The independent state lock permits disable.
    _flight: File,
}

impl PaidReservation {
    pub fn key_id(&self) -> &str {
        self.candidate.key_id()
    }
    pub fn secret(&self) -> &str {
        self.candidate.secret()
    }
    /// Keep this guard through the first poll of the outbound request only.
    /// A concurrent stop must either win before dispatch or see an in-flight request.
    pub(crate) fn dispatch_guard(&self) -> Result<File, PaidError> {
        let (lock, state) = self.vault.locked_state()?;
        if state.pending != Some(self.index) || state.charges[self.index].key_id != self.key_id() {
            return Err(PaidError::InvalidState);
        }
        let key = state
            .keys
            .iter()
            .find(|key| key.id == self.key_id())
            .ok_or(PaidError::NotFound)?;
        if !state.eligible(key, state.now()) {
            return Err(PaidError::ConsentRequired);
        }
        Ok(lock)
    }

    pub fn finish(self, actual_micro_usd: Option<u64>, billing: bool) -> Result<(), PaidError> {
        let (_lock, mut state) = self.vault.locked_state()?;
        if state.pending != Some(self.index) || state.charges[self.index].key_id != self.key_id() {
            return Err(PaidError::InvalidState);
        }
        let now = state.now();
        let day = state.day(now);
        let charge = &mut state.charges[self.index];
        // A missing measurement cannot make any reservation disappear.
        if let Some(amount) = actual_micro_usd {
            charge.amount = amount;
        }
        charge.at = now;
        // Count the completed cost against every local day the request was
        // in flight. No midnight handoff can release the previous day reserve.
        charge.end_day = day;
        state.latest_day = day;
        let org = charge.organization.clone();
        state.latest_time = now;
        if billing {
            state.quarantine(org);
        }
        state.pending = None;
        self.vault.save(&state)
    }
}

impl PaidVault {
    pub fn new(home: &Path) -> Self {
        Self {
            dir: home.join("api-keys"),
        }
    }

    pub fn register(&self, input: &str, label: &str) -> Result<PaidKeyView, PaidError> {
        self.register_inner(input, label, None, None)
            .map(|(key, _)| key)
    }

    pub fn register_with_caps(
        &self,
        input: &str,
        label: &str,
        caps: PaidCaps,
        revision: &str,
    ) -> Result<(PaidKeyView, String), PaidError> {
        self.register_inner(input, label, Some(caps), Some(revision))
    }

    fn register_inner(
        &self,
        input: &str,
        label: &str,
        caps: Option<PaidCaps>,
        revision: Option<&str>,
    ) -> Result<(PaidKeyView, String), PaidError> {
        let secret = extract_key(input)?;
        let label = label.trim();
        if label.is_empty()
            || label.chars().count() > 80
            || label.chars().any(|ch| ch.is_control())
            || label.to_ascii_lowercase().contains("sk-ant-")
        {
            return Err(PaidError::InvalidLabel);
        }
        let fingerprint = digest(secret.as_bytes());
        let (_lock, mut state) = self.locked_state()?;
        self.check_revision(revision)?;
        if caps.is_some_and(|v| !v.valid(state.now())) {
            return Err(PaidError::InvalidCaps);
        }
        if let Some(key) = state.keys.iter().find(|key| key.fingerprint == fingerprint) {
            return Err(PaidError::Duplicate(key.id.clone()));
        }
        let id = loop {
            let id = format!("ck-{:06x}", rand::random::<u32>() & 0xffffff);
            if !state.keys.iter().any(|key| key.id == id) {
                break id;
            }
        };
        let key = Key {
            id,
            label: label.to_owned(),
            fingerprint,
            encrypted: encrypt(&secret)?,
            organization: None,
            enabled: false,
            caps,
        };
        let view = state.view(&key);
        state.keys.push(key);
        let new_revision = self.save_settings(&state)?;
        Ok((view, new_revision))
    }

    pub fn list(&self) -> Result<Vec<PaidKeyView>, PaidError> {
        self.list_versioned().map(|(_, keys)| keys)
    }

    pub fn quarantined(&self) -> Result<bool, PaidError> {
        let (_lock, state) = self.locked_state()?;
        Ok(!state.quarantined_organizations.is_empty())
    }

    // Polling the tray and inspecting a candidate must not occupy the only
    // dispatch slot. Probe it only to distinguish a live charge from an
    // orphan. Never wait for flight while holding state: finish needs state.
    fn locked_snapshot(&self) -> Result<(File, State), PaidError> {
        let (lock, mut state) = self.locked_state()?;
        if state.pending.is_some()
            && let Some(_flight) = self.try_flight()?
            && state.recover_orphan()
        {
            self.save(&state)?;
        }
        Ok((lock, state))
    }

    pub fn list_versioned(&self) -> Result<(String, Vec<PaidKeyView>), PaidError> {
        let (_lock, state) = self.locked_snapshot()?;
        Ok((
            self.revision()?,
            state.keys.iter().map(|key| state.view(key)).collect(),
        ))
    }

    // Change the revision under the same state lock, including for a no-op
    // emergency stop. Leave the ledger readable by the previous release.
    // An interrupted write can invalidate a page but cannot authorize spending.
    fn revision(&self) -> Result<String, PaidError> {
        let path = self.dir.join("settings.rev");
        match crate::platform::read_takeover_bytes(&path).map_err(|_| PaidError::Unavailable)? {
            Some(bytes) if bytes.len() == 32 => Ok(digest(&bytes)),
            Some(_) => Err(PaidError::InvalidState),
            None => Ok("initial".to_owned()),
        }
    }
    fn check_revision(&self, expected: Option<&str>) -> Result<(), PaidError> {
        if let Some(expected) = expected
            && expected != self.revision()?
        {
            return Err(PaidError::Stale);
        }
        Ok(())
    }
    fn save_settings(&self, state: &State) -> Result<String, PaidError> {
        let bytes = rand::random::<[u8; 32]>();
        crate::platform::atomic_write_binding(&self.dir.join("settings.rev"), &bytes)
            .map_err(|_| PaidError::Unavailable)?;
        self.save(state)?;
        Ok(digest(&bytes))
    }

    pub fn edit_caps(
        &self,
        id: &str,
        caps: PaidCaps,
        revision: &str,
        consent: bool,
    ) -> Result<(), PaidError> {
        self.store_caps(id, caps, false, consent, Some(revision), None)
    }
    pub fn enable_checked(
        &self,
        id: &str,
        caps: PaidCaps,
        revision: &str,
    ) -> Result<(), PaidError> {
        self.store_caps(id, caps, true, true, Some(revision), None)
    }
    pub fn enable(&self, id: &str, caps: PaidCaps) -> Result<(), PaidError> {
        self.store_caps(id, caps, true, true, None, None)
    }
    pub(super) fn store_caps(
        &self,
        id: &str,
        caps: PaidCaps,
        activate: bool,
        consent: bool,
        revision: Option<&str>,
        verified: Option<&str>,
    ) -> Result<(), PaidError> {
        let (_lock, mut state) = self.locked_state()?;
        self.check_revision(revision)?;
        let now = state.now();
        if !caps.valid(now) {
            return Err(PaidError::InvalidCaps);
        }
        let index = state
            .keys
            .iter()
            .position(|key| key.id == id)
            .ok_or(PaidError::NotFound)?;
        if let Some(org) = verified {
            set_verified_organization(&mut state.keys[index], org)?;
        }
        let key = &state.keys[index];
        if !consent
            && (activate
                || key.enabled
                || (key.organization.is_some()
                    && state
                        .keys
                        .iter()
                        .any(|k| k.enabled && k.organization == key.organization)))
        {
            return Err(PaidError::ConsentRequired);
        }
        if activate && state.keys[index].organization.is_none() {
            return Err(PaidError::OrganizationRequired);
        }
        if state.quarantined(&state.keys[index]) {
            return Err(PaidError::Quarantined);
        }
        if state.pending.is_some() {
            return Err(PaidError::Pending);
        }
        state.keys[index].caps = Some(caps);
        state.keys[index].enabled |= activate;
        state.latest_time = now;
        state.latest_day = state.day(now);
        self.save_settings(&state).map(|_| ())
    }

    pub fn disable(&self, id: Option<&str>) -> Result<(), PaidError> {
        let (_lock, mut state) = self.locked_state()?;
        match id {
            Some(id) => {
                state
                    .keys
                    .iter_mut()
                    .find(|key| key.id == id)
                    .ok_or(PaidError::NotFound)?
                    .enabled = false
            }
            None => state.keys.iter_mut().for_each(|key| key.enabled = false),
        }
        self.save_settings(&state).map(|_| ())
    }

    pub fn set_organization(&self, id: &str, org: &str) -> Result<(), PaidError> {
        let (_lock, mut state) = self.locked_state()?;
        let key = state
            .keys
            .iter_mut()
            .find(|key| key.id == id)
            .ok_or(PaidError::NotFound)?;
        // Association can lower the effective budget of a peer, even if
        // this key stays off. A previously reserved request must settle first.
        if state.pending.is_some() && key.organization.is_none() && key.caps.is_some() {
            return Err(PaidError::Pending);
        }
        set_verified_organization(key, org)?;
        self.save_settings(&state).map(|_| ())
    }

    pub(super) fn check_recovery(&self, id: &str, revision: &str) -> Result<(), PaidError> {
        let (_lock, state) = self.locked_state()?;
        self.check_revision(Some(revision))?;
        recovery_organization(&state, id)?;
        Ok(())
    }

    pub(super) fn recover_verified(
        &self,
        id: &str,
        revision: &str,
        verified: &str,
    ) -> Result<(), PaidError> {
        let Some(_flight) = self.try_flight()? else {
            return Err(PaidError::Pending);
        };
        let (_lock, mut state) = self.locked_state()?;
        self.check_revision(Some(revision))?;
        let org = recovery_organization(&state, id)?.to_owned();
        if org != digest(verified.as_bytes()) {
            return Err(PaidError::OrganizationChanged);
        }
        // Clearing quarantine and disabling every associated key must be one
        // state write. Existing caps, charges and monotonic timestamps stay intact.
        for key in &mut state.keys {
            if key.organization.as_deref() == Some(org.as_str()) {
                key.enabled = false;
            }
        }
        state
            .quarantined_organizations
            .retain(|value| value != &org);
        self.save_settings(&state).map(|_| ())
    }

    pub fn probe(&self, id: &str) -> Result<PaidCandidate, PaidError> {
        let (_lock, state) = self.locked_state()?;
        let key = state
            .keys
            .iter()
            .find(|key| key.id == id)
            .ok_or(PaidError::NotFound)?;
        candidate(key)
    }

    pub fn candidate(&self) -> Result<Option<PaidCandidate>, PaidError> {
        let (_lock, state) = self.locked_snapshot()?;
        if state.pending.is_some() {
            return Ok(None);
        }
        let now = state.now();
        state
            .keys
            .iter()
            .find(|key| state.fits(key, now, "", 1))
            .map(candidate)
            .transpose()
    }

    pub fn reserve(
        &self,
        id: &str,
        session_id: &str,
        estimated_micro_usd: u64,
    ) -> Result<Option<PaidReservation>, PaidError> {
        let (_lock, mut state) = self.locked_state()?;
        let Some(flight) = self.try_flight()? else {
            return Ok(None);
        };
        if state.recover_orphan() {
            self.save(&state)?;
        }
        let now = state.now();
        let session = digest(session_id.as_bytes());
        let key = state
            .keys
            .iter()
            .find(|key| key.id == id)
            .ok_or(PaidError::NotFound)?;
        if !state.fits(key, now, &session, estimated_micro_usd) {
            return Ok(None);
        }
        let candidate = candidate(key)?;
        let charge = Charge {
            key_id: id.to_owned(),
            organization: key
                .organization
                .clone()
                .ok_or(PaidError::OrganizationRequired)?,
            session,
            at: now,
            start_day: state.day(now),
            end_day: state.day(now),
            amount: estimated_micro_usd,
        };
        let index = state.charges.len();
        state.charges.push(charge);
        state.pending = Some(index);
        state.latest_time = now;
        state.latest_day = state.day(now);
        self.save(&state)?;
        Ok(Some(PaidReservation {
            vault: self.clone(),
            candidate,
            index,
            _flight: flight,
        }))
    }

    fn locked_state(&self) -> Result<(File, State), PaidError> {
        let lock = self.open_lock("state.lock")?;
        FileExt::lock_exclusive(&lock).map_err(|_| PaidError::Unavailable)?;
        let path = self.dir.join("state.json");
        let state = read_state(&path)?;
        state.validate()?;
        Ok((lock, state))
    }

    fn try_flight(&self) -> Result<Option<File>, PaidError> {
        let lock = self.open_lock("flight.lock")?;
        match FileExt::try_lock_exclusive(&lock) {
            Ok(()) => Ok(Some(lock)),
            Err(error) if error.kind() == fs2::lock_contended_error().kind() => Ok(None),
            Err(_) => Err(PaidError::Unavailable),
        }
    }

    #[cfg(windows)]
    fn open_lock(&self, name: &str) -> Result<File, PaidError> {
        crate::platform::ensure_private_dir_all(&self.dir).map_err(|_| PaidError::Unavailable)?;
        crate::platform::open_reset_credit_lock(&self.dir.join(name))
            .map_err(|_| PaidError::Unavailable)
    }

    #[cfg(not(windows))]
    fn open_lock(&self, _: &str) -> Result<File, PaidError> {
        Err(PaidError::Unavailable)
    }

    fn save(&self, state: &State) -> Result<(), PaidError> {
        let bytes = serde_json::to_vec(state).map_err(|_| PaidError::InvalidState)?;
        if bytes.len() > MAX_STATE_BYTES {
            return Err(PaidError::Unavailable);
        }
        crate::platform::atomic_write_binding(&self.dir.join("state.json"), &bytes)
            .map_err(|_| PaidError::Unavailable)
    }
}

#[cfg(windows)]
fn read_state(path: &Path) -> Result<State, PaidError> {
    // This reader rejects reparse points and malformed/oversized input. A
    // corrupted checkpoint must never look like a fresh account vault.
    let Some(bytes) =
        crate::platform::read_takeover_bytes(path).map_err(|_| PaidError::InvalidState)?
    else {
        return Ok(State::default());
    };
    serde_json::from_slice(&bytes).map_err(|_| PaidError::InvalidState)
}

#[cfg(not(windows))]
fn read_state(_: &Path) -> Result<State, PaidError> {
    Err(PaidError::Unavailable)
}

fn recovery_organization<'a>(state: &'a State, id: &str) -> Result<&'a str, PaidError> {
    let key = state
        .keys
        .iter()
        .find(|key| key.id == id)
        .ok_or(PaidError::NotFound)?;
    let org = key
        .organization
        .as_deref()
        .ok_or(PaidError::OrganizationRequired)?;
    if state.pending.is_some() {
        return Err(PaidError::Pending);
    }
    if !state.quarantined(key) {
        return Err(PaidError::NotQuarantined);
    }
    // A quarantined organization cannot reserve another charge. A zero
    // settlement of its last request therefore identifies a confirmed rejection;
    // an orphan retains its strictly positive reservation. Missing or nonzero
    // last charges do not establish that the quarantine is safe to clear.
    let last = state
        .charges
        .iter()
        .rev()
        .find(|charge| charge.organization == org);
    if last.is_none_or(|charge| charge.amount != 0) {
        return Err(PaidError::RecoveryUncertain);
    }
    Ok(org)
}

fn set_verified_organization(key: &mut Key, org: &str) -> Result<(), PaidError> {
    if org.is_empty()
        || org.len() > 128
        || !org.bytes().all(key_char)
        || org.to_ascii_lowercase().contains("sk-ant-")
    {
        return Err(PaidError::OrganizationRequired);
    }
    let organization = digest(org.as_bytes());
    if key
        .organization
        .as_ref()
        .is_some_and(|existing| existing != &organization)
    {
        return Err(PaidError::OrganizationChanged);
    }
    key.organization = Some(organization);
    Ok(())
}

fn key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn extract_key(input: &str) -> Result<Zeroizing<String>, PaidError> {
    let mut result = None;
    for (start, _) in input.match_indices("sk-ant-") {
        let suffix = &input[start + 7..];
        let length = suffix.bytes().take_while(|byte| key_char(*byte)).count();
        let suffix = &suffix[..length];
        if suffix.starts_with("oat") || suffix.starts_with("admin") {
            return Err(PaidError::UnsupportedKey);
        }
        if length >= 20 {
            if result.is_some() {
                return Err(PaidError::InvalidKey);
            }
            result = Some(Zeroizing::new(input[start..start + 7 + length].to_owned()));
        }
    }
    result.ok_or(PaidError::InvalidKey)
}

fn local_day(timestamp: i64) -> i32 {
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map(|time| time.date_naive().num_days_from_ce())
        .unwrap_or(i32::MAX)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn candidate(key: &Key) -> Result<PaidCandidate, PaidError> {
    let secret = decrypt(&key.encrypted)?;
    if digest(secret.as_bytes()) != key.fingerprint {
        return Err(PaidError::InvalidState);
    }
    Ok(PaidCandidate {
        key_id: key.id.clone(),
        secret,
    })
}

#[cfg(windows)]
fn encrypt(secret: &str) -> Result<String, PaidError> {
    crate::platform::encrypt_api_key(secret).map_err(|_| PaidError::Unavailable)
}
#[cfg(windows)]
fn decrypt(encoded: &str) -> Result<Zeroizing<String>, PaidError> {
    crate::platform::decrypt_api_key(encoded).map_err(|_| PaidError::InvalidState)
}
#[cfg(not(windows))]
fn encrypt(_: &str) -> Result<String, PaidError> {
    Err(PaidError::Unavailable)
}
#[cfg(not(windows))]
fn decrypt(_: &str) -> Result<Zeroizing<String>, PaidError> {
    Err(PaidError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = concat!("sk-", "ant-abcdefghijklmnopqrstuvwxyz0123456789");
    const SECOND: &str = concat!("sk-", "ant-9876543210abcdefghijklmnopqrstuvwxyz");
    const ORG: &str = "organization-id";

    fn caps() -> PaidCaps {
        PaidCaps {
            daily: 1000,
            total: Some(1000),
            per_session: Some(70),
            per_request: Some(50),
            rolling_5h: Some(100),
            rolling_7d: Some(200),
            expires_at: None,
        }
    }

    #[test]
    fn extracts_one_key_without_accepting_other_credentials() {
        assert_eq!(
            extract_key(&format!("ANTHROPIC_API_KEY={SECRET}\n"))
                .unwrap()
                .as_str(),
            SECRET
        );
        assert!(matches!(extract_key("nothing"), Err(PaidError::InvalidKey)));
        assert!(matches!(
            extract_key(&format!("{SECRET}\n{SECOND}")),
            Err(PaidError::InvalidKey)
        ));
        assert!(matches!(
            extract_key(concat!("sk-", "ant-oat-abcdefghijklmnopqrstuvwxyz")),
            Err(PaidError::UnsupportedKey)
        ));
        assert!(matches!(
            extract_key(concat!("sk-", "ant-admin-abcdefghijklmnopqrstuvwxyz")),
            Err(PaidError::UnsupportedKey)
        ));
    }

    fn model_key() -> Key {
        Key {
            id: "ck-123456".into(),
            label: "synthetic".into(),
            fingerprint: digest(SECRET.as_bytes()),
            encrypted: "synthetic-not-a-dpapi-envelope".into(),
            organization: Some(digest(ORG.as_bytes())),
            enabled: true,
            caps: Some(caps()),
        }
    }

    #[test]
    fn admission_checks_each_cap_and_rolling_window() {
        let mut state = State::default();
        state.keys.push(model_key());
        let now = 10 * SEVEN_DAYS;
        assert!(state.fits(&state.keys[0], now, "session", 50));
        assert!(!state.fits(&state.keys[0], now, "session", 51));
        state.charges.push(Charge {
            key_id: state.keys[0].id.clone(),
            organization: state.keys[0].organization.clone().unwrap(),
            session: "session".into(),
            at: now,
            start_day: local_day(now),
            end_day: local_day(now),
            amount: 60,
        });
        assert!(!state.fits(&state.keys[0], now, "session", 11));
        assert!(!state.fits(&state.keys[0], now, "other", 41));
        assert!(state.fits(&state.keys[0], now + FIVE_HOURS, "other", 50));
        state.charges[0].amount = 190;
        assert!(!state.fits(&state.keys[0], now + FIVE_HOURS, "other", 11));
        assert!(state.fits(&state.keys[0], now + SEVEN_DAYS, "other", 50));
        state.charges[0].amount = 990;
        assert!(!state.fits(&state.keys[0], now + SEVEN_DAYS, "other", 11));
        state.keys[0].caps.as_mut().unwrap().expires_at = Some(now);
        assert!(!state.fits(&state.keys[0], now, "other", 1));
    }

    #[test]
    fn local_daily_cap_is_shared_and_counts_inflight_across_midnight() {
        let mut state = State::default();
        let mut first = model_key();
        first.caps = Some(PaidCaps {
            daily: 20,
            total: None,
            per_session: None,
            per_request: None,
            rolling_5h: None,
            rolling_7d: None,
            expires_at: None,
        });
        let mut second = model_key();
        second.id = "ck-abcdef".into();
        second.caps = Some(PaidCaps {
            daily: 30,
            ..first.caps.unwrap()
        });
        state.keys.extend([first, second]);
        let now = 10 * SEVEN_DAYS;
        let before_day = state.day(now);
        // Choose a later timestamp guaranteed to reach another local date.
        let after = now + 2 * 24 * 60 * 60;
        let after_day = state.day(after);
        assert!(after_day > before_day);
        assert!(state.fits(&state.keys[0], now, "session", 20));
        state.charges.push(Charge {
            key_id: state.keys[0].id.clone(),
            organization: state.keys[0].organization.clone().unwrap(),
            session: "session".into(),
            at: now,
            start_day: before_day,
            end_day: before_day,
            amount: 20,
        });
        assert!(!state.fits(&state.keys[1], now, "other", 1));
        state.keys[0].enabled = false;
        assert!(!state.fits(&state.keys[1], now, "other", 1));

        // A pending reservation remains visible on each new day until settlement.
        state.pending = Some(0);
        assert_eq!(state.daily_spent(&state.keys[1], after), 20);
        state.pending = None;
        state.charges[0].end_day = after_day;
        state.latest_day = after_day;
        state.latest_time = after;
        assert!(!state.fits(&state.keys[1], after, "other", 1));
        // Moving the clock/date backwards cannot give another daily allowance.
        assert!(!state.fits(&state.keys[1], now, "other", 1));
        assert!(state.fits(&state.keys[1], after + 2 * 24 * 60 * 60, "other", 20));
        assert_eq!(state.total_spent(&state.keys[1]), 20);
    }
    #[cfg(windows)]
    fn private_vault() -> (tempfile::TempDir, PaidVault) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        crate::platform::create_private_directory_new(&home).unwrap();
        (root, PaidVault::new(&home))
    }

    #[cfg(windows)]
    #[test]
    fn disable_wins_over_pending_verification_and_unsent_request() {
        let (_root, vault) = private_vault();
        let (revision, _) = vault.list_versioned().unwrap();
        let (key, revision) = vault
            .register_with_caps(SECRET, "one", caps(), &revision)
            .unwrap();
        vault.disable(None).unwrap();
        assert!(matches!(
            vault.store_caps(&key.id, caps(), true, true, Some(&revision), Some(ORG)),
            Err(PaidError::Stale)
        ));
        vault.set_organization(&key.id, ORG).unwrap();
        vault.enable(&key.id, caps()).unwrap();
        let permit = vault.reserve(&key.id, "synthetic", 1).unwrap().unwrap();
        assert!(permit.dispatch_guard().is_ok());
        let (rev, _) = vault.list_versioned().unwrap();
        let (peer, _) = vault
            .register_with_caps(SECOND, "peer", caps(), &rev)
            .unwrap();
        assert!(matches!(
            vault.set_organization(&peer.id, ORG),
            Err(PaidError::Pending)
        ));
        vault.disable(None).unwrap();
        assert!(permit.dispatch_guard().is_err());
        permit.finish(Some(0), false).unwrap();
        assert_eq!(vault.list().unwrap()[0].daily_spent, 0);
    }

    #[cfg(windows)]
    #[test]
    fn disabled_peer_caps_need_consent_and_never_toggle() {
        let (_root, vault) = private_vault();
        let a = vault.register(SECRET, "a").unwrap();
        let b = vault.register(SECOND, "b").unwrap();
        for key in [&a, &b] {
            vault.set_organization(&key.id, ORG).unwrap();
            vault.enable(&key.id, caps()).unwrap();
        }
        vault.disable(Some(&a.id)).unwrap();
        let (rev, _) = vault.list_versioned().unwrap();
        let higher = PaidCaps {
            daily: 500,
            total: None,
            ..caps()
        };
        assert!(matches!(
            vault.edit_caps(&a.id, higher, &rev, false),
            Err(PaidError::ConsentRequired)
        ));
        vault.edit_caps(&a.id, higher, &rev, true).unwrap();
        let keys = vault.list().unwrap();
        assert!(!keys[0].enabled && keys[1].enabled);
        assert!(matches!(
            vault.enable_checked(&a.id, higher, &rev),
            Err(PaidError::Stale)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn encrypted_registration_and_disabled_default() {
        let (_root, vault) = private_vault();
        let key = vault.register(SECRET, "synthetic").unwrap();
        assert!(!key.enabled);
        assert!(vault.candidate().unwrap().is_none());
        assert!(vault.reserve(&key.id, "session", 1).unwrap().is_none());
        assert!(matches!(
            vault.enable(&key.id, caps()),
            Err(PaidError::OrganizationRequired)
        ));
        assert!(matches!(
            vault.register(SECOND, SECRET),
            Err(PaidError::InvalidLabel)
        ));
        assert!(matches!(
            vault.register(SECRET, "duplicate"),
            Err(PaidError::Duplicate(_))
        ));
        assert_eq!(vault.probe(&key.id).unwrap().secret(), SECRET);
        let bytes = std::fs::read(vault.dir.join("state.json")).unwrap();
        assert!(
            !bytes
                .windows(SECRET.len())
                .any(|window| window == SECRET.as_bytes())
        );
        let public = serde_json::to_string(&vault.list().unwrap()).unwrap();
        assert!(!public.contains(SECRET));
        assert!(!public.contains("encrypted"));
    }

    #[cfg(windows)]
    #[test]
    fn idle_tray_and_candidate_reads_leave_the_dispatch_slot_untouched() {
        let (_root, vault) = private_vault();
        let key = vault.register(SECRET, "synthetic").unwrap();
        vault.set_organization(&key.id, ORG).unwrap();
        vault.enable(&key.id, caps()).unwrap();
        let path = vault.dir.join("flight.lock");
        assert!(!path.try_exists().unwrap());
        assert_eq!(vault.list_versioned().unwrap().1.len(), 1);
        assert!(!path.try_exists().unwrap());
        assert!(vault.candidate().unwrap().is_some());
        assert!(!path.try_exists().unwrap());

        let request = vault.reserve(&key.id, "session", 1).unwrap().unwrap();
        assert!(path.try_exists().unwrap());
        assert!(vault.list().unwrap()[0].in_flight);
        assert!(vault.candidate().unwrap().is_none());
        assert!(vault.reserve(&key.id, "other", 1).unwrap().is_none());
        request.finish(Some(1), false).unwrap();
        assert!(vault.candidate().unwrap().is_some());
    }

    #[cfg(windows)]
    #[test]
    fn restart_preserves_budget_and_orphan_charges_and_quarantines_organization() {
        let (_root, vault) = private_vault();
        let key = vault.register(SECRET, "synthetic").unwrap();
        let second = vault.register(SECOND, "second").unwrap();
        for id in [&key.id, &second.id] {
            vault.set_organization(id, ORG).unwrap();
            vault.enable(id, caps()).unwrap();
        }

        let reservation = vault.reserve(&key.id, "session", 50).unwrap().unwrap();
        assert!(vault.reserve(&second.id, "other", 1).unwrap().is_none());
        assert!(vault.list().unwrap().iter().any(|key| key.in_flight));
        reservation.finish(Some(40), false).unwrap();

        let restarted = vault.clone();
        assert!(restarted.reserve(&key.id, "session", 31).unwrap().is_none());
        let reservation = restarted.reserve(&key.id, "session", 30).unwrap().unwrap();
        drop(reservation);

        let views = restarted.list().unwrap();
        assert!(views.iter().all(|view| view.total_spent == 70));
        assert!(views.iter().all(|view| view.quarantined && !view.in_flight));
        assert!(restarted.candidate().unwrap().is_none());
        assert!(matches!(
            restarted.enable(&second.id, caps()),
            Err(PaidError::Quarantined)
        ));
        assert!(restarted.reserve(&second.id, "other", 1).unwrap().is_none());
        assert!(
            !std::fs::read_to_string(vault.dir.join("state.json"))
                .unwrap()
                .contains("\"session\":\"session\"")
        );
    }

    #[cfg(windows)]
    #[test]
    fn recovery_requires_confirmed_rejection_and_disables_all_organization_keys() {
        let (_root, vault) = private_vault();
        let a = vault.register(SECRET, "a").unwrap();
        let b = vault.register(SECOND, "b").unwrap();
        for key in [&a, &b] {
            vault.set_organization(&key.id, ORG).unwrap();
            vault.enable(&key.id, caps()).unwrap();
        }
        vault
            .reserve(&a.id, "session", 20)
            .unwrap()
            .unwrap()
            .finish(Some(15), false)
            .unwrap();
        let reservation = vault.reserve(&a.id, "session", 30).unwrap().unwrap();
        let (revision, _) = vault.list_versioned().unwrap();
        assert!(matches!(
            vault.recover_verified(&a.id, &revision, ORG),
            Err(PaidError::Pending)
        ));
        reservation.finish(Some(0), true).unwrap();
        assert!(vault.quarantined().unwrap());
        assert!(matches!(
            vault.recover_verified(&a.id, &revision, "org-different"),
            Err(PaidError::OrganizationChanged)
        ));
        vault.disable(Some(&a.id)).unwrap();
        assert!(matches!(
            vault.recover_verified(&a.id, &revision, ORG),
            Err(PaidError::Stale)
        ));
        let (revision, _) = vault.list_versioned().unwrap();
        vault.check_recovery(&b.id, &revision).unwrap();
        vault.recover_verified(&b.id, &revision, ORG).unwrap();
        assert!(!vault.quarantined().unwrap());
        for key in vault.list().unwrap() {
            assert!(!key.enabled && !key.quarantined);
            assert_eq!(key.caps, Some(caps()));
            assert_eq!(key.total_spent, 15);
            assert_eq!(key.daily_spent, 15);
        }
        assert!(vault.candidate().unwrap().is_none());
        assert!(matches!(
            vault.enable_checked(&a.id, caps(), &revision),
            Err(PaidError::Stale)
        ));
        vault.enable(&a.id, caps()).unwrap();
        assert!(vault.candidate().unwrap().is_some());
    }

    #[cfg(windows)]
    #[test]
    fn recovery_cannot_clear_an_uncertain_charge_or_orphan() {
        for orphan in [false, true] {
            let (_root, vault) = private_vault();
            let key = vault.register(SECRET, "a").unwrap();
            vault.set_organization(&key.id, ORG).unwrap();
            vault.enable(&key.id, caps()).unwrap();
            let reservation = vault.reserve(&key.id, "session", 30).unwrap().unwrap();
            if orphan {
                drop(reservation);
            } else {
                reservation.finish(None, true).unwrap();
            }
            let (revision, views) = vault.list_versioned().unwrap();
            assert!(views[0].quarantined);
            assert!(matches!(
                vault.check_recovery(&key.id, &revision),
                Err(PaidError::RecoveryUncertain)
            ));
            assert!(matches!(
                vault.recover_verified(&key.id, &revision, ORG),
                Err(PaidError::RecoveryUncertain)
            ));
            assert_eq!(vault.list().unwrap()[0].total_spent, 30);
        }
    }

    #[cfg(windows)]
    #[test]
    fn missing_usage_and_billing_failure_remain_charged() {
        let (_root, vault) = private_vault();
        let key = vault.register(SECRET, "synthetic").unwrap();
        vault.set_organization(&key.id, ORG).unwrap();
        vault.enable(&key.id, caps()).unwrap();
        vault
            .reserve(&key.id, "session", 50)
            .unwrap()
            .unwrap()
            .finish(None, false)
            .unwrap();
        assert_eq!(vault.list().unwrap()[0].total_spent, 50);
        vault
            .reserve(&key.id, "other", 40)
            .unwrap()
            .unwrap()
            .finish(None, true)
            .unwrap();
        let view = &vault.list().unwrap()[0];
        assert_eq!(view.total_spent, 90);
        assert!(view.quarantined);
        vault.disable(None).unwrap();
        assert!(!vault.list().unwrap()[0].enabled);
        assert!(matches!(
            vault.enable(&key.id, caps()),
            Err(PaidError::Quarantined)
        ));
    }
}
