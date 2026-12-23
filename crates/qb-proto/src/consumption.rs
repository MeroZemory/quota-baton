//! Response of `GET /admin/v1/consumption`: ready sums per slot, account and model.
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Deserializer, Serialize};

fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsumptionStep {
    Hour,
    Day,
}

/// A measure is listed only when the core records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsumptionMetric {
    Tokens,
    Requests,
    Tools,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "contract-tests"), serde(deny_unknown_fields))]
pub struct ConsumptionResponse {
    /// Start of the first slot and end of the last one, in the core's local zone.
    pub from: DateTime<FixedOffset>,
    pub to: DateTime<FixedOffset>,
    pub step: ConsumptionStep,
    pub metrics: Vec<ConsumptionMetric>,
    pub rows: Vec<ConsumptionRow>,
    /// Some requests in the range may be missing from the sums.
    pub incomplete: bool,
}

/// `cached`, `fresh` and `written` never overlap, for either provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "contract-tests"), serde(deny_unknown_fields))]
pub struct ConsumptionRow {
    pub at: DateTime<FixedOffset>,
    pub account: String,
    #[serde(deserialize_with = "required_nullable")]
    pub model: Option<String>,
    pub requests: u64,
    pub cached: u64,
    pub fresh: u64,
    pub written: u64,
    /// Null when no request of the row recorded it; never a stand-in zero.
    #[serde(deserialize_with = "required_nullable")]
    pub output: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    pub tools: Option<u64>,
    /// Requests that reported no token usage. They are part of `requests`.
    pub unmeasured: u64,
    /// Present only when `output` or `tools` is a sum over part of the requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrecorded: Option<ConsumptionUnrecorded>,
}

/// Requests of the row that a non-null sum leaves out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "contract-tests"), serde(deny_unknown_fields))]
pub struct ConsumptionUnrecorded {
    /// Requests with token usage but without an output count.
    pub output: u64,
    /// Requests without a tool-call count.
    pub tools: u64,
}
