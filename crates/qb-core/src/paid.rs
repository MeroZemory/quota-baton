pub mod pricing;
mod vault;
pub use vault::*;

use reqwest::{StatusCode, header::HeaderValue};
use std::time::Duration;

fn safe_organization(value: &HeaderValue) -> Option<&str> {
    let value = value.to_str().ok()?;
    // Provider IDs may be prefixed or UUIDs. Never persist arbitrary header
    // content (including a reflected API key).
    let prefixed = value.starts_with("org-") && value.len() > 4;
    let uuid = value.len() == 36
        && value.bytes().enumerate().all(|(index, b)| match index {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    ((prefixed || uuid)
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !value.contains("sk-ant"))
    .then_some(value)
}

pub async fn verify(vault: &PaidVault, id: &str) -> Result<(), PaidError> {
    let org = verified_organization(vault, id).await?;
    vault.set_organization(id, &org)
}

pub async fn verify_and_enable(
    vault: &PaidVault,
    id: &str,
    caps: PaidCaps,
    revision: &str,
) -> Result<(), PaidError> {
    let org = verified_organization(vault, id).await?;
    vault.store_caps(id, caps, true, true, Some(revision), Some(&org))
}

/// After the operator has checked billing, verify the key's existing organization
/// and clear only a confirmed rejection quarantine. All its keys stay disabled.
pub async fn recover(vault: &PaidVault, id: &str, revision: &str) -> Result<(), PaidError> {
    vault.check_recovery(id, revision)?;
    let org = verified_organization(vault, id).await?;
    vault.recover_verified(id, revision, &org)
}

async fn verified_organization(vault: &PaidVault, id: &str) -> Result<String, PaidError> {
    let candidate = vault.probe(id)?;
    let mut api_key =
        HeaderValue::from_str(candidate.secret()).map_err(|_| PaidError::InvalidKey)?;
    api_key.set_sensitive(true);
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| PaidError::Unavailable)?;
    let response = client
        .get("https://api.anthropic.com/v1/models")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .map_err(|_| PaidError::Unavailable)?;
    if response.status() != StatusCode::OK {
        return Err(PaidError::Verification(response.status().as_u16()));
    }
    let org = response
        .headers()
        .get("anthropic-organization-id")
        .and_then(safe_organization)
        .ok_or(PaidError::OrganizationRequired)?;
    Ok(org.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_safe_organization_headers() {
        assert_eq!(
            safe_organization(&HeaderValue::from_static("org-abc")),
            Some("org-abc")
        );
        assert_eq!(
            safe_organization(&HeaderValue::from_static(
                "01234567-0123-0123-0123-0123456789ab"
            )),
            Some("01234567-0123-0123-0123-0123456789ab")
        );
        assert_eq!(
            safe_organization(&HeaderValue::from_static("org-sk-ant-api03-secret")),
            None
        );
        assert_eq!(
            safe_organization(&HeaderValue::from_static("other output")),
            None
        );
    }
}
