//! Cross-process serialization for settings, reservations and the first HTTP poll.
//! Never store account secrets, provider bodies or raw grant IDs here.
use super::*;
use std::{collections::VecDeque, fs::File, path::Path};

const LIMIT: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Permission {
    pub binding: String,
    pub generation: u64,
    pub next: DateTime<Utc>,
    pub expires: Option<DateTime<Utc>>,
    pub plan: Option<Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_sha256: Option<String>,
    pub digest: String,
    pub warned: DateTime<Utc>,
    pub expires: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub owner: u64,
    pub account: String,
    pub expires: DateTime<Utc>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Book {
    pub(super) version: u8,
    pub revision: u64,
    pub enabled: BTreeMap<String, Permission>,
    pub events: VecDeque<Event>,
    pub warning: Option<Kind>,
    pub attempted: Option<DateTime<Utc>>,
    pub pending: Option<Pending>,
}

impl Default for Book {
    fn default() -> Self {
        Self {
            version: 1,
            revision: 0,
            enabled: BTreeMap::new(),
            events: VecDeque::new(),
            warning: None,
            attempted: None,
            pending: None,
        }
    }
}

impl Book {
    pub fn advance(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    pub fn notice(
        &mut self,
        now: DateTime<Utc>,
        id: &str,
        expires: Option<DateTime<Utc>>,
        kind: Kind,
    ) {
        let sequence = self.advance();
        self.events.push_front(Event {
            sequence,
            at: now.to_rfc3339(),
            account: id.into(),
            expires_at: expires.map(|t| t.to_rfc3339()),
            kind,
        });
        self.events.truncate(32);
    }

    pub fn trip(&mut self, now: DateTime<Utc>, id: &str, kind: Kind) {
        self.enabled.clear();
        self.warning = Some(kind);
        self.notice(now, id, None, kind);
    }

    pub fn until(&self) -> Option<DateTime<Utc>> {
        self.attempted
            .and_then(|t| t.checked_add_signed(Delta::hours(1)))
    }

    pub fn locked_out(&self, now: DateTime<Utc>) -> bool {
        self.attempted.is_some() && self.until().is_none_or(|until| now < until)
    }

    pub fn recover(&mut self, owner: u64, now: DateTime<Utc>) {
        if let Some(p) = self.pending.as_ref()
            && p.owner != owner
        {
            let id = p.account.clone();
            self.pending = None;
            self.trip(now, &id, Kind::UncertainStop);
        }
    }

    pub fn matches(&self, id: &str, expected: &Permission) -> bool {
        self.enabled.get(id) == Some(expected)
    }

    pub fn retire_plan(&mut self, id: &str) {
        let Some(slot) = self.enabled.get_mut(id) else {
            return;
        };
        if slot.once_sha256.is_some() {
            self.enabled.remove(id);
        } else if let Some(plan) = slot.plan.take() {
            slot.next = plan.expires;
        } else {
            return;
        }
        self.advance();
    }

    pub fn skip(&mut self, id: &str, now: DateTime<Utc>, kind: Kind) {
        let Some(slot) = self.enabled.get_mut(id) else {
            return;
        };
        let expires = slot.expires;
        if slot.once_sha256.is_some() {
            self.enabled.remove(id);
            self.notice(now, id, expires, kind);
            return;
        }
        slot.plan = None;
        slot.next = expires
            .filter(|t| *t > now)
            .unwrap_or(now + Delta::minutes(5));
        self.notice(now, id, expires, kind);
    }

    fn read(file: &Path) -> Result<Self, Error> {
        match crate::platform::read_private_bytes(file, LIMIT) {
            Ok(bytes) => {
                let value: Self = serde_json::from_slice(&bytes).map_err(|_| Error::Unknown)?;
                if value.version != 1
                    || value.revision > u64::MAX - 512
                    || value.enabled.len() > 128
                    || value.events.len() > 32
                    || (value.warning.is_some() && !value.enabled.is_empty())
                    || value.enabled.values().any(|p| {
                        p.generation == 0
                            || p.generation > value.revision
                            || p.binding.len() != 64
                            || p.once_sha256.as_ref().is_some_and(|hash| {
                                p.expires.is_none()
                                    || hash.len() != 64
                                    || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                            || p.plan.as_ref().is_some_and(|plan| {
                                p.expires != Some(plan.expires)
                                    || plan.grant_sha256.as_ref().is_some_and(|h| {
                                        h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit())
                                    })
                                    || plan.digest.len() != 64
                                    || plan.expires.signed_duration_since(plan.warned)
                                        > Delta::minutes(10)
                                    || plan.expires.signed_duration_since(plan.warned)
                                        < Delta::minutes(9)
                            })
                    })
                {
                    return Err(Error::Unknown);
                }
                Ok(value)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(Error::Unavailable),
        }
    }

    pub fn snapshot(home: &Path) -> Result<Self, Error> {
        let directory = home.join("state/reset-credits");
        let mut book = Self::read(&directory.join("automation.json"))?;
        if !book.enabled.is_empty() || book.warning.is_some() {
            match crate::platform::read_private_bytes(&directory.join("last-manual.json"), 128) {
                Ok(bytes) => {
                    let stamp: DateTime<Utc> =
                        serde_json::from_slice(&bytes).map_err(|_| Error::Unknown)?;
                    book.attempted = book.attempted.max(Some(stamp));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(Error::Unavailable),
            }
        }
        Ok(book)
    }

    fn gate(home: &Path) -> Result<File, Error> {
        let directory = home.join("state/reset-credits");
        crate::platform::ensure_private_dir_all(&directory).map_err(|_| Error::Unavailable)?;
        let guard = crate::platform::open_reset_credit_lock(&directory.join("automation.lock"))
            .map_err(|_| Error::Unavailable)?;
        // Only synchronous filesystem work and at most the first send poll
        // are protected. No provider response can keep StopAll waiting.
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while fs2::FileExt::try_lock_exclusive(&guard).is_err() {
            if std::time::Instant::now() >= until {
                return Err(Error::Busy);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(guard)
    }

    // Manual consent does not depend on deserializing or updating automation
    // settings. Record just the timestamp for the independent automatic guard.
    pub fn manual_guard(
        home: &Path,
        deadline: DateTime<Utc>,
        closed: impl FnOnce() -> bool,
    ) -> Result<File, Error> {
        let guard = Self::gate(home)?;
        let now = Utc::now();
        if now >= deadline || closed() {
            return Err(Error::Stale);
        }
        let bytes = serde_json::to_vec(&now).map_err(|_| Error::Unavailable)?;
        crate::platform::atomic_write_binding(
            &home.join("state/reset-credits/last-manual.json"),
            &bytes,
        )
        .map_err(|_| Error::Unavailable)?;
        Ok(guard)
    }

    pub fn transact<T>(
        home: &Path,
        f: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<(T, File), Error> {
        let directory = home.join("state/reset-credits");
        let guard = Self::gate(home)?;
        let file = directory.join("automation.json");
        let mut journal = Self::snapshot(home)?;
        let before = journal.clone();
        let result = f(&mut journal);
        if journal != before {
            let bytes = serde_json::to_vec(&journal).map_err(|_| Error::Unavailable)?;
            if bytes.len() > LIMIT {
                return Err(Error::Unavailable);
            }
            crate::platform::atomic_write_binding(&file, &bytes).map_err(|_| Error::Unavailable)?;
        }
        result.map(|v| (v, guard))
    }
}
