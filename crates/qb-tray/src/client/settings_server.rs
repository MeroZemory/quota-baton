use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use qb_core::paid::{PaidCaps, PaidKeyView, PaidVault};
use qb_proto::admin_account::AdminUserState;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use super::{AccountAction, AccountPatch, AdminClient, ClientError};

const LIMIT: usize = 64 * 1024;
const IDLE: Duration = Duration::from_secs(15 * 60);
const LIFETIME: Duration = Duration::from_secs(2 * 60 * 60);

/// What the page may ask the tray to show. None of these changes a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayRequest {
    ResetAutomation,
    AddAccount,
    Takeover,
    OpenConfig,
    OpenLogs,
}

struct Session {
    client: AdminClient,
    host: String,
    origin: String,
    token: Zeroizing<String>,
    secret_key: Zeroizing<[u8; 32]>,
    last_use: Mutex<Instant>,
    expires_at: Instant,
    expires_at_unix: i64,
    operation: tokio::sync::Mutex<()>,
    tray: Box<dyn Fn(TrayRequest) + Send + Sync>,
    changed: Box<dyn Fn() + Send + Sync>,
}

/// The capability is held in the URL fragment and the short-lived listener.
pub async fn serve(
    client: AdminClient,
    tray: impl Fn(TrayRequest) + Send + Sync + 'static,
    changed: impl Fn() + Send + Sync + 'static,
    ready: impl FnOnce(String) + Send,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let host = listener.local_addr()?.to_string();
    let origin = format!("http://{host}");
    let token = Zeroizing::new(
        rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    );
    let secret_key = Zeroizing::new(rand::random::<[u8; 32]>());
    let key_hex = Zeroizing::new(
        secret_key
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    );
    let url = format!("{origin}/#{}.{}", token.as_str(), key_hex.as_str());
    let session = Arc::new(Session {
        client,
        host,
        origin,
        token,
        secret_key,
        last_use: Mutex::new(Instant::now()),
        expires_at: Instant::now() + LIFETIME,
        expires_at_unix: chrono::Utc::now().timestamp() + LIFETIME.as_secs() as i64,
        operation: tokio::sync::Mutex::new(()),
        tray: Box::new(tray),
        changed: Box::new(changed),
    });
    let app = Router::new()
        .route(
            "/",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../settings/index.html"),
                )
            }),
        )
        .route(
            "/settings.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../settings/settings.css"),
                )
            }),
        )
        .route(
            "/settings.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../settings/settings.js"),
                )
            }),
        )
        .route("/api", post(api))
        .layer(middleware::from_fn_with_state(session.clone(), security))
        .with_state(session.clone());
    ready(url);
    let expire = async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if expired(&session) {
                break;
            }
        }
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(expire)
        .await?;
    Ok(())
}

fn last_used(session: &Session) -> Instant {
    *session
        .last_use
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

fn expired(session: &Session) -> bool {
    Instant::now() >= session.expires_at || last_used(session).elapsed() >= IDLE
}

fn asset(content_type: &'static str, content: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type)], content).into_response()
}

fn exactly(headers: &HeaderMap, name: &str, expected: &str) -> bool {
    let all = headers.get_all(name);
    let mut values = all.iter();
    values
        .next()
        .is_some_and(|v| v.as_bytes() == expected.as_bytes())
        && values.next().is_none()
}

fn token_matches(headers: &HeaderMap, expected: &str) -> bool {
    let all = headers.get_all("x-qb-session");
    let mut values = all.iter();
    let Some(actual) = values.next() else {
        return false;
    };
    values.next().is_none()
        && actual.as_bytes().len() == expected.len()
        && bool::from(actual.as_bytes().ct_eq(expected.as_bytes()))
}

fn valid_host_origin(headers: &HeaderMap, host: &str, origin: &str, api: bool) -> bool {
    exactly(headers, "host", host)
        && ((!api && !headers.contains_key("origin")) || exactly(headers, "origin", origin))
}

async fn security(State(session): State<Arc<Session>>, req: Request, next: Next) -> Response {
    let is_api = req.uri().path() == "/api";
    let headers = req.headers();
    let mut response = if !valid_host_origin(headers, &session.host, &session.origin, is_api)
        || (is_api && !token_matches(headers, session.token.as_str()))
        || expired(&session)
    {
        failure(
            StatusCode::FORBIDDEN,
            "Settings session expired or unauthorized",
        )
    } else {
        next.run(req).await
    };
    let headers = response.headers_mut();
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
        ("cross-origin-resource-policy", "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn failure(status: StatusCode, error: &'static str) -> Response {
    (status, Json(json!({"ok":false,"error":error}))).into_response()
}

fn core_error(error: ClientError) -> &'static str {
    match error {
        ClientError::Http(StatusCode::CONFLICT) => "Settings changed. Refresh and try again.",
        _ => "Core rejected the settings request",
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Read,
    Display {
        revision: String,
        language: String,
        theme: String,
    },
    Notifications {
        revision: String,
        burst_new_sessions: u32,
    },
    /// Tray limit placement; the core accepts only its known values.
    TrayLimits {
        revision: String,
        limit_layout: String,
        limit_text: String,
    },
    DefaultSpread {
        revision: String,
        spread_threshold: Option<usize>,
        gate_weekly_pct: Option<f64>,
    },
    Spread {
        revision: String,
        id: String,
        spread_threshold: Option<usize>,
    },
    Reserve {
        revision: String,
        id: String,
        reserve_5h: u8,
        reserve_7d: u8,
    },
    Account {
        revision: String,
        id: String,
        operation: String,
        #[serde(default)]
        accept_paid: bool,
    },
    ResetSettings,
    AddAccount,
    OpenTakeover,
    OpenConfig,
    OpenLogs,
    AddKey {
        paid_revision: String,
        label: String,
        #[serde(deserialize_with = "secret")]
        secret: Zeroizing<String>,
        caps: PaidCaps,
        #[serde(default)]
        enable: bool,
        #[serde(default)]
        accept_paid: bool,
    },
    VerifyKey {
        id: String,
    },
    RecoverKey {
        id: String,
        paid_revision: String,
        acknowledge: bool,
    },
    EnableKey {
        paid_revision: String,
        id: String,
        caps: PaidCaps,
        #[serde(default)]
        accept_paid: bool,
    },
    DisableKey {
        id: String,
    },
    KeyCaps {
        paid_revision: String,
        id: String,
        caps: PaidCaps,
        #[serde(default)]
        accept_paid: bool,
    },
    DisableKeys,
}

fn secret<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(deserializer).map(Zeroizing::new)
}

fn decrypt_secret(key: &[u8; 32], encrypted: &str) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    const INVALID: &str = "Invalid encrypted API key";
    let mut data = Zeroizing::new(Vec::with_capacity(encrypted.len() / 2));
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(INVALID),
    };
    let chunks = encrypted.as_bytes().chunks_exact(2);
    if !chunks.remainder().is_empty() || encrypted.len() < (12 + 16 + 1) * 2 {
        return Err(INVALID);
    }
    for pair in chunks {
        data.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    let nonce = Nonce::try_assume_unique_for_key(&data[..12]).map_err(|_| INVALID)?;
    let cipher = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| INVALID)?);
    // AES-GCM verifies the entire ciphertext before exposing plaintext.
    let plaintext_len = cipher
        .open_in_place(nonce, Aad::empty(), &mut data[12..])
        .map_err(|_| INVALID)?
        .len();
    data.copy_within(12..12 + plaintext_len, 0);
    data[plaintext_len..].zeroize();
    data.truncate(plaintext_len);
    Ok(data)
}

#[derive(Deserialize)]
struct LiveSettings {
    revision: String,
    theme: String,
    language: String,
    /// Absent from an older core: the page shows the defaults.
    #[serde(default = "default_limit_layout")]
    limit_layout: String,
    #[serde(default = "default_limit_text")]
    limit_text: String,
    burst_new_sessions: u32,
    spread_threshold: usize,
    gate_weekly_pct: Option<f64>,
    gate_weekly_pct_max: Option<f64>,
    accounts: BTreeMap<String, AccountSettings>,
    runtime: Option<qb_core::settings_live::RuntimeSettings>,
}

fn default_limit_layout() -> String {
    "stacked".into()
}
fn default_limit_text() -> String {
    "inline".into()
}

#[derive(Deserialize)]
struct AccountSettings {
    spread_threshold: Option<usize>,
}

async fn live(client: &AdminClient) -> Result<LiveSettings, &'static str> {
    client.get("/admin/v1/settings").await.map_err(core_error)
}

async fn patch(client: &AdminClient, payload: Value) -> Result<(), &'static str> {
    let response = client
        .request(reqwest::Method::PATCH, "/admin/v1/settings")
        .json(&payload)
        .send()
        .await
        .map_err(|_| "Core unavailable")?;
    AdminClient::check_response(response)
        .await
        .map_err(core_error)?;
    Ok(())
}

fn check_revision(expected: &str, live: &LiveSettings) -> Result<(), &'static str> {
    if expected != live.revision {
        return Err("Settings changed. Refresh and try again.");
    }
    Ok(())
}

async fn patch_account_guarded(
    client: &AdminClient,
    id: &str,
    payload: Value,
) -> Result<(), &'static str> {
    let response = client
        .request(reqwest::Method::PATCH, &format!("/admin/v1/accounts/{id}"))
        .json(&payload)
        .send()
        .await
        .map_err(|_| "Core unavailable")?;
    AdminClient::check_response(response)
        .await
        .map_err(core_error)?;
    Ok(())
}

async fn account_exists(client: &AdminClient, id: &str) -> Result<(), &'static str> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Invalid account ID");
    }
    let snapshot = client.snapshot().await.map_err(core_error)?;
    if !snapshot.accounts.iter().any(|account| account.id == id) {
        return Err("Account not found");
    }
    Ok(())
}

fn key_state(all: &[PaidKeyView], key: &PaidKeyView) -> Value {
    let effective_daily = key.organization.as_ref().and_then(|org| {
        all.iter()
            .filter(|peer| peer.organization.as_ref() == Some(org))
            .filter_map(|peer| peer.caps.map(|caps| caps.daily))
            .min()
    });
    let effective_total = key.organization.as_ref().and_then(|org| {
        all.iter()
            .filter(|peer| peer.organization.as_ref() == Some(org))
            .filter_map(|peer| peer.caps.and_then(|caps| caps.total))
            .min()
    });
    let shared_active = key.organization.as_ref().is_some_and(|org| {
        all.iter().any(|peer| {
            peer.id != key.id && peer.enabled && peer.organization.as_ref() == Some(org)
        })
    });
    json!({
        "id":key.id,"label":key.label,"enabled":key.enabled,
        "verified":key.organization.is_some(),"effective_daily":effective_daily,
        "effective_total":effective_total,"shared_active":shared_active,
        "quarantined":key.quarantined,"in_flight":key.in_flight,
        "daily_spent":key.daily_spent,"caps":key.caps
    })
}

async fn read_state(session: &Session, vault: &PaidVault) -> Result<Value, &'static str> {
    let settings = live(&session.client).await?;
    let snapshot = session.client.snapshot().await.map_err(core_error)?;
    let runtime_mismatch = settings.runtime.as_ref().is_none_or(|runtime| {
        runtime.burst_new_sessions != settings.burst_new_sessions
            || runtime.spread_threshold != settings.spread_threshold
            || runtime.gate_weekly_pct != settings.gate_weekly_pct
            || snapshot.accounts.iter().any(|account| {
                let expected = settings
                    .accounts
                    .get(&account.id)
                    .and_then(|a| a.spread_threshold)
                    .unwrap_or(settings.spread_threshold);
                runtime.account_spread_thresholds.get(&account.id) != Some(&expected)
            })
    });
    let accounts: Vec<_> = snapshot.accounts.iter().map(|account| {
        json!({
            "id":account.id,"label":if account.label.is_empty() { &account.email } else { &account.label },"provider":account.provider,
            "reserve_5h":account.reserve_5h,"reserve_7d":account.reserve_7d,
            "drain":account.drain,"enabled":account.user_state != AdminUserState::Disabled,
            "paused":account.user_state == AdminUserState::Paused,
            "allow_credits":account.allow_credits,
            "credit_balance":account.credits.as_ref().and_then(|credit| credit.balance),
            "spread_threshold":settings.accounts.get(&account.id).and_then(|a| a.spread_threshold),
            "effective_spread_threshold":settings.runtime.as_ref().and_then(|runtime| runtime.account_spread_thresholds.get(&account.id))
        })
    }).collect();
    let (paid_revision, keys) = vault.list_versioned().map_err(paid_error)?;
    let keys: Vec<_> = keys.iter().map(|key| key_state(&keys, key)).collect();
    Ok(json!({
        "revision":settings.revision,"theme":settings.theme,"language":settings.language,
        "limit_layout":settings.limit_layout,"limit_text":settings.limit_text,
        "version":env!("CARGO_PKG_VERSION"),
        "burst_new_sessions":settings.burst_new_sessions,"spread_threshold":settings.spread_threshold,
        "gate_weekly_pct":settings.gate_weekly_pct,"gate_weekly_pct_max":settings.gate_weekly_pct_max,
        "accounts":accounts,"keys":keys,"paid_revision":paid_revision,
        "runtime":settings.runtime,"runtime_mismatch":runtime_mismatch,
        "expires_at":session.expires_at_unix
    }))
}

fn paid_error(error: qb_core::paid::PaidError) -> &'static str {
    use qb_core::paid::PaidError::*;
    match error {
        InvalidKey | UnsupportedKey => "Invalid Claude API key",
        InvalidLabel => "Invalid API key label",
        Duplicate(_) => "API key already registered",
        OrganizationRequired | OrganizationChanged => "Verified API organization required",
        InvalidCaps => "All spending limits must be positive and expiry must be in the future",
        Quarantined => "API key or organization quarantined",
        NotQuarantined => "Organization is not quarantined",
        RecoveryUncertain => "Cannot recover because the request charge is uncertain",
        Pending => "A paid request is pending",
        Verification(_) => "API key verification failed",
        Stale => "API key settings changed. Refresh and try again.",
        ConsentRequired => "Paid usage requires explicit consent",
        NotFound => "API key not found",
        _ => "API key operation failed",
    }
}

fn consent(accepted: bool) -> Result<(), &'static str> {
    if accepted {
        Ok(())
    } else {
        Err("Paid usage requires explicit consent")
    }
}

async fn apply(session: &Session, vault: &PaidVault, action: Action) -> Result<(), &'static str> {
    let client = &session.client;
    match action {
        Action::Read => {}
        Action::Display {
            revision,
            language,
            theme,
        } => {
            patch(
                client,
                json!({"revision":revision,"language":language,"theme":theme}),
            )
            .await?;
        }
        Action::Notifications {
            revision,
            burst_new_sessions,
        } => {
            patch(
                client,
                json!({"revision":revision,"burst_new_sessions":burst_new_sessions}),
            )
            .await?;
        }
        Action::DefaultSpread {
            revision,
            spread_threshold,
            gate_weekly_pct,
        } => {
            patch(
                client,
                json!({"revision":revision,"spread_threshold":spread_threshold,"gate_weekly_pct":gate_weekly_pct}),
            )
            .await?;
        }
        Action::Spread {
            revision,
            id,
            spread_threshold,
        } => {
            account_exists(client, &id).await?;
            patch(client,json!({"revision":revision,"accounts":{(id):{"spread_threshold":spread_threshold}}})).await?;
        }
        Action::Reserve {
            revision,
            id,
            reserve_5h,
            reserve_7d,
        } => {
            account_exists(client, &id).await?;
            check_revision(&revision, &live(client).await?)?;
            patch_account_guarded(
                client,
                &id,
                json!({"revision":revision,"reserve_5h":reserve_5h,"reserve_7d":reserve_7d}),
            )
            .await?;
        }
        Action::Account {
            revision,
            id,
            operation,
            accept_paid,
        } => {
            account_exists(client, &id).await?;
            match operation.as_str() {
                "enable" | "disable" => {
                    check_revision(&revision, &live(client).await?)?;
                    let action = if operation == "enable" {
                        AccountAction::Enable
                    } else {
                        AccountAction::Disable
                    };
                    client
                        .account_action(&id, action)
                        .await
                        .map_err(core_error)?;
                }
                "drain" | "undrain" => {
                    patch_account_guarded(
                        client,
                        &id,
                        json!({"revision":revision,"drain":operation=="drain"}),
                    )
                    .await?;
                }
                "credits_on" => {
                    consent(accept_paid)?;
                    patch_account_guarded(
                        client,
                        &id,
                        json!({"revision":revision,"allow_credits":true}),
                    )
                    .await?;
                }
                "credits_off" => {
                    client
                        .patch_account(
                            &id,
                            AccountPatch {
                                allow_credits: Some(false),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(core_error)?;
                }
                _ => return Err("Invalid account operation"),
            }
        }
        Action::TrayLimits {
            revision,
            limit_layout,
            limit_text,
        } => {
            patch(
                client,
                json!({"revision":revision,"limit_layout":limit_layout,"limit_text":limit_text}),
            )
            .await?;
        }
        Action::ResetSettings => (session.tray)(TrayRequest::ResetAutomation),
        Action::AddAccount => (session.tray)(TrayRequest::AddAccount),
        Action::OpenTakeover => (session.tray)(TrayRequest::Takeover),
        Action::OpenConfig => (session.tray)(TrayRequest::OpenConfig),
        Action::OpenLogs => (session.tray)(TrayRequest::OpenLogs),
        Action::AddKey {
            paid_revision,
            label,
            secret,
            caps,
            enable,
            accept_paid,
        } => {
            let decrypted = decrypt_secret(&session.secret_key, &secret)?;
            let secret =
                std::str::from_utf8(&decrypted).map_err(|_| "Invalid encrypted API key")?;
            if !caps.valid(chrono::Utc::now().timestamp()) {
                return Err(
                    "All spending limits must be positive and expiry must be in the future",
                );
            }
            if enable {
                consent(accept_paid)?;
            }
            let (key, new_revision) = vault
                .register_with_caps(secret, &label, caps, &paid_revision)
                .map_err(paid_error)?;
            if enable {
                qb_core::paid::verify_and_enable(vault, &key.id, caps, &new_revision)
                    .await
                    .map_err(|_| "Key registered but not enabled")?;
            }
        }
        Action::VerifyKey { id } => {
            qb_core::paid::verify(vault, &id)
                .await
                .map_err(paid_error)?;
        }
        Action::RecoverKey {
            id,
            paid_revision,
            acknowledge,
        } => {
            if !acknowledge {
                return Err("Recovery requires explicit confirmation");
            }
            qb_core::paid::recover(vault, &id, &paid_revision)
                .await
                .map_err(paid_error)?;
        }
        Action::EnableKey {
            paid_revision,
            id,
            caps,
            accept_paid,
        } => {
            consent(accept_paid)?;
            vault
                .enable_checked(&id, caps, &paid_revision)
                .map_err(paid_error)?;
        }
        Action::DisableKey { id } => vault.disable(Some(&id)).map_err(paid_error)?,
        Action::KeyCaps {
            paid_revision,
            id,
            caps,
            accept_paid,
        } => {
            vault
                .edit_caps(&id, caps, &paid_revision, accept_paid)
                .map_err(paid_error)?;
        }
        Action::DisableKeys => vault.disable(None).map_err(paid_error)?,
    }
    Ok(())
}

async fn api(State(session): State<Arc<Session>>, req: Request) -> Response {
    if !exactly(req.headers(), "content-type", "application/json") {
        return failure(StatusCode::BAD_REQUEST, "JSON required");
    }
    // Authenticate before reading the body. Neither the body nor upstream
    // error text is logged or echoed, since they may contain a pasted key.
    let bytes = match tokio::time::timeout(Duration::from_secs(5), to_bytes(req.into_body(), LIMIT))
        .await
    {
        Ok(Ok(bytes)) => bytes,
        Err(_) => return failure(StatusCode::REQUEST_TIMEOUT, "Request timed out"),
        Ok(Err(_)) => return failure(StatusCode::PAYLOAD_TOO_LARGE, "Request too large"),
    };
    let decoded = serde_json::from_slice::<Action>(&bytes);
    // Wipe the request buffer when it is exclusively owned. The decoded key
    // has its own zeroizing allocation, including while waiting for admission.
    if let Ok(mut bytes) = bytes.try_into_mut() {
        bytes[..].zeroize();
    }
    let action = match decoded {
        Ok(action) => action,
        Err(_) => return failure(StatusCode::BAD_REQUEST, "Invalid settings request"),
    };
    let _op = session.operation.lock().await;
    if expired(&session) {
        return failure(StatusCode::FORBIDDEN, "Settings session expired");
    }
    *session
        .last_use
        .lock()
        .unwrap_or_else(|err| err.into_inner()) = Instant::now();
    let home = match qb_core::home() {
        Ok(home) => home,
        Err(_) => {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Settings storage unavailable",
            );
        }
    };
    let vault = PaidVault::new(&home);
    let is_read = matches!(&action, Action::Read);
    let changed = !matches!(
        &action,
        Action::Read
            | Action::ResetSettings
            | Action::AddAccount
            | Action::OpenTakeover
            | Action::OpenConfig
            | Action::OpenLogs
    );
    if let Err(error) = apply(&session, &vault, action).await {
        return failure(StatusCode::BAD_REQUEST, error);
    }
    if changed {
        (session.changed)();
    }
    match read_state(&session, &vault).await {
        Ok(state) if state["runtime_mismatch"] == true => Json(json!({"ok":true,"state":state,
            "warning":"Saved settings differ from the running core. Refresh to confirm."}))
        .into_response(),
        Ok(state) => Json(json!({"ok":true,"state":state})).into_response(),
        Err(_) if !is_read => Json(json!({"ok":true,"state":null,
            "warning":"Settings saved, but state refresh failed. Refresh to confirm."}))
        .into_response(),
        Err(error) => failure(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_key_is_bound_to_session_and_rejects_tampering() {
        let key = [7; 32];
        let nonce = [12; 12];
        let mut ciphertext = b"synthetic test only".to_vec();
        let cipher = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap());
        cipher
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::empty(),
                &mut ciphertext,
            )
            .unwrap();
        let encode = |ciphertext: &[u8]| {
            nonce
                .iter()
                .chain(ciphertext)
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        assert_eq!(
            &*decrypt_secret(&key, &encode(&ciphertext)).unwrap(),
            b"synthetic test only"
        );
        assert!(decrypt_secret(&[9; 32], &encode(&ciphertext)).is_err());
        ciphertext[0] ^= 1;
        assert!(decrypt_secret(&key, &encode(&ciphertext)).is_err());
        assert!(decrypt_secret(&key, "not encrypted").is_err());
    }

    #[test]
    fn browser_boundary_requires_exact_origin_host_and_capability() {
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1:1234"));
        assert!(valid_host_origin(
            &headers,
            "127.0.0.1:1234",
            "http://127.0.0.1:1234",
            false
        ));
        assert!(!valid_host_origin(
            &headers,
            "127.0.0.1:1234",
            "http://127.0.0.1:1234",
            true
        ));
        headers.insert("origin", HeaderValue::from_static("http://127.0.0.1:1234"));
        assert!(valid_host_origin(
            &headers,
            "127.0.0.1:1234",
            "http://127.0.0.1:1234",
            true
        ));
        headers.insert("host", HeaderValue::from_static("evil.example:1234"));
        assert!(!valid_host_origin(
            &headers,
            "127.0.0.1:1234",
            "http://127.0.0.1:1234",
            true
        ));
        headers.insert("x-qb-session", HeaderValue::from_static("secret"));
        assert!(token_matches(&headers, "secret"));
        assert!(!token_matches(&headers, "secreT"));
        headers.append("x-qb-session", HeaderValue::from_static("secret"));
        assert!(!token_matches(&headers, "secret"));
    }

    #[test]
    fn tray_limits_and_tray_requests_decode_strictly() {
        assert!(matches!(
            serde_json::from_str::<Action>(
                r#"{"action":"tray_limits","revision":"r","limit_layout":"stacked","limit_text":"inline"}"#
            ),
            Ok(Action::TrayLimits { .. })
        ));
        // Both values are sent together; a half request is not a save.
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"tray_limits","revision":"r","limit_layout":"side"}"#
            )
            .is_err()
        );
        for (wire, expected) in [
            ("add_account", "AddAccount"),
            ("open_takeover", "OpenTakeover"),
            ("open_config", "OpenConfig"),
            ("open_logs", "OpenLogs"),
            ("reset_settings", "ResetSettings"),
        ] {
            let action =
                serde_json::from_str::<Action>(&format!(r#"{{"action":"{wire}"}}"#)).unwrap();
            let name = match action {
                Action::AddAccount => "AddAccount",
                Action::OpenTakeover => "OpenTakeover",
                Action::OpenConfig => "OpenConfig",
                Action::OpenLogs => "OpenLogs",
                Action::ResetSettings => "ResetSettings",
                _ => "other",
            };
            assert_eq!(name, expected);
        }
        // An older core without the two fields reads as the defaults.
        let live: LiveSettings = serde_json::from_value(json!({
            "revision":"new", "theme":"dark", "language":"ko", "burst_new_sessions":5,
            "spread_threshold":4,"accounts":{}
        }))
        .unwrap();
        assert_eq!(
            (live.limit_layout.as_str(), live.limit_text.as_str()),
            ("stacked", "inline")
        );
    }

    #[test]
    fn conflicts_and_consent_fail_closed() {
        let live: LiveSettings = serde_json::from_value(json!({
            "revision":"new", "theme":"dark", "language":"ko", "burst_new_sessions":5,
            "spread_threshold":4,"accounts":{}
        }))
        .unwrap();
        assert!(check_revision("old", &live).is_err());
        assert!(check_revision("new", &live).is_ok());
        assert!(consent(false).is_err());
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"recover_key","id":"ck-abcdef","paid_revision":"paid"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"recover_key","id":"ck-abcdef","acknowledge":true}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"enable_key","id":"a","accept_paid":true}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"account","id":"a","operation":"credits_on","accept_paid":true}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<Action>(r#"{"action":"account","revision":"new","id":"a","operation":"credits_on","accept_paid":true,"accept_paid":false}"#).is_err());
        assert!(
            matches!(serde_json::from_str::<Action>(r#"{"action":"account","revision":"new","id":"a","operation":"credits_on","accept_paid":true}"#),Ok(Action::Account{revision,accept_paid:true,..}) if revision == "new")
        );
    }

    #[test]
    fn key_projection_hides_org_and_uses_disabled_org_caps() {
        fn key(id: &str, daily: u64, enabled: bool) -> PaidKeyView {
            PaidKeyView {
                id: id.to_owned(),
                label: id.to_owned(),
                enabled,
                organization: Some("org-secret".to_owned()),
                quarantined: false,
                caps: Some(PaidCaps {
                    daily,
                    total: Some(daily * 2),
                    per_session: None,
                    per_request: None,
                    rolling_5h: None,
                    rolling_7d: None,
                    expires_at: None,
                }),
                total_spent: 0,
                daily_spent: 0,
                rolling_5h_spent: 0,
                rolling_7d_spent: 0,
                in_flight: false,
            }
        }
        let keys = vec![key("a", 100, true), key("b", 50, false)];
        let view = key_state(&keys, &keys[0]);
        assert_eq!(view["effective_daily"], 50);
        assert_eq!(view["effective_total"], 100);
        assert_eq!(view["shared_active"], false);
        assert_eq!(key_state(&keys, &keys[1])["shared_active"], true);
        assert!(view.get("organization").is_none());
        assert!(!view.to_string().contains("org-secret"));
    }
}
