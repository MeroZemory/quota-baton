//! Authenticated management of future, per-account expiry actions.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub revision: u64,
    pub accounts: Vec<Account>,
    pub events: Vec<Event>,
    pub warning: Option<Kind>,
    pub blocked_until: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub binding: String,
    pub label: String,
    pub provider: String,
    pub enabled: bool,
    pub allowed: bool,
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub at: String,
    pub account: String,
    pub expires_at: Option<String>,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Scheduled,
    Used,
    LowBenefit,
    Changed,
    Unavailable,
    NotApplied,
    RapidStop,
    UncertainStop,
    StorageStop,
    ClockStop,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub revision: u64,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Enable {
        account: String,
        binding: String,
        consent: String,
    },
    /// 지정한 Codex 리셋권 한 장에만 유효하다. 원래 ID는 저장하지 않는다.
    EnableOnce {
        account: String,
        binding: String,
        consent: String,
        grant_sha256: String,
        expires_at: String,
    },
    Disable {
        account: String,
    },
    StopAll,
}
