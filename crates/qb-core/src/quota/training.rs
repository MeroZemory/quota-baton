//! Whether Anthropic may train on one Claude account's conversations: the choice
//! Claude Code shows as /privacy-settings. That command needs a login held by
//! Claude Code itself, so behind this relay it can only be offered per account.
//! Every answer is a live read. Nothing is stored, and a refusal never changes
//! the account's health.
use super::*;
use qb_proto::training::Training;
use reqwest::{Method, StatusCode};

const SETTINGS: &str = "/api/oauth/account/settings";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrainingError {
    NotFound,
    /// Not a Claude account, or it needs a new sign-in.
    Excluded,
    /// The provider answered and the choice is not what was asked for.
    Refused,
    /// Nothing was changed.
    Unavailable,
    /// A change was sent and what it did could not be read back.
    Unknown,
}
impl From<PollError> for TrainingError {
    fn from(error: PollError) -> Self {
        match error {
            PollError::NotFound => Self::NotFound,
            PollError::Excluded => Self::Excluded,
            _ => Self::Unavailable,
        }
    }
}

/// Business plans are under commercial terms and have no such choice.
fn consumer(account: &Account) -> bool {
    !matches!(account.plan.as_deref(), Some("team" | "enterprise"))
}

impl UsagePoller {
    pub(crate) async fn training(&self, id: &str) -> Result<Training, TrainingError> {
        if !consumer(&self.training_account(id).await?) {
            return Ok(Training::default());
        }
        let (status, body) = self.account_settings(id, None).await?;
        if matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) {
            return Err(TrainingError::Refused);
        }
        if !status.is_success() {
            return Err(TrainingError::Unavailable);
        }
        // Only a stated choice or an explicit "not chosen yet" is an answer.
        let value: serde_json::Value =
            serde_json::from_slice(&body).map_err(|_| TrainingError::Unavailable)?;
        let allowed = match value.get("grove_enabled") {
            Some(serde_json::Value::Bool(allowed)) => Some(*allowed),
            Some(serde_json::Value::Null) => None,
            _ => return Err(TrainingError::Unavailable),
        };
        Ok(Training {
            applies: true,
            allowed,
            changed_at: value["grove_updated_at"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc)),
        })
    }

    /// Setting a value twice is harmless, so what counts is what a fresh read
    /// says afterwards, not the answer to the change.
    pub(crate) async fn set_training(
        &self,
        id: &str,
        allowed: bool,
    ) -> Result<Training, TrainingError> {
        if !consumer(&self.training_account(id).await?) {
            return Err(TrainingError::Refused);
        }
        let sent = self.account_settings(id, Some(allowed)).await;
        match self.training(id).await {
            Ok(now) if now.allowed == Some(allowed) => Ok(now),
            Ok(_) if sent.is_ok() => Err(TrainingError::Refused),
            // A request that got no answer may still arrive after this read.
            _ => Err(TrainingError::Unknown),
        }
    }

    async fn training_account(&self, id: &str) -> Result<Account, TrainingError> {
        let account = self.load(id).await?;
        if account.provider != Provider::Claude
            || matches!(account.health, Health::NeedsRelogin { .. })
        {
            return Err(TrainingError::Excluded);
        }
        Ok(account)
    }

    async fn account_settings(
        &self,
        id: &str,
        change: Option<bool>,
    ) -> Result<(StatusCode, zeroize::Zeroizing<Vec<u8>>), PollError> {
        let endpoint = format!("{}{SETTINGS}", self.bases[0]);
        #[cfg(any(test, feature = "testkit"))]
        if !crate::oauth::claude_profile::synthetic_endpoint(&endpoint) {
            return Err(PollError::Unavailable);
        }
        let gates = self
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if crate::relay::credentials::is_linked(&self.load(id).await?) {
            gates
                .reload_linked(
                    self.store.clone(),
                    self.obs.clone(),
                    id.into(),
                    "before_poll",
                )
                .await
                .map_err(|_| PollError::Unavailable)?;
        }
        let (mut account, mut tokens) = gates
            .before_request(self.store.clone(), self.obs.clone(), id.into())
            .await
            .map_err(|_| PollError::Unavailable)?;
        for attempt in 0..2 {
            let mut request = self
                .client
                .request(
                    if change.is_some() {
                        Method::PATCH
                    } else {
                        Method::GET
                    },
                    &endpoint,
                )
                .timeout(Duration::from_secs(10))
                .bearer_auth(&tokens.access_token)
                .header("Accept", "application/json")
                .header(
                    "User-Agent",
                    concat!("quota-baton/", env!("CARGO_PKG_VERSION")),
                )
                .header("anthropic-beta", "oauth-2025-04-20");
            if let Some(allowed) = change {
                request = request.json(&serde_json::json!({"grove_enabled": allowed}));
            }
            let mut response = request.send().await.map_err(|_| PollError::Unavailable)?;
            let status = response.status();
            let mut body = zeroize::Zeroizing::new(Vec::new());
            while let Some(chunk) = response.chunk().await.map_err(|_| PollError::Unavailable)? {
                if body.len() + chunk.len() > MAX_BODY {
                    return Err(PollError::Unavailable);
                }
                body.extend_from_slice(&chunk);
            }
            if status != StatusCode::UNAUTHORIZED {
                return Ok((status, body));
            }
            match self
                .poll_after_401(&gates, account, &tokens, &body, attempt)
                .await?
            {
                Some((updated, refreshed)) => {
                    account = updated;
                    tokens = refreshed;
                }
                None => return Err(PollError::Unavailable),
            }
        }
        Err(PollError::Unavailable)
    }
}
