//! Whether the provider may train on one account's conversations.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Training {
    /// False for a plan that has no such choice (Team, Enterprise).
    pub applies: bool,
    /// Absent when nobody has chosen yet.
    pub allowed: Option<bool>,
    pub changed_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTraining {
    pub allowed: bool,
}
