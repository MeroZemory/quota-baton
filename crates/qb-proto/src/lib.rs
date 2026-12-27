use serde::{Deserialize, Serialize};

pub mod admin_account;
pub mod admin_account_error;
pub mod admin_action;
pub mod admin_adopt;
pub mod admin_boxes;
pub mod admin_control;
pub mod admin_error;
pub mod admin_import;
pub mod admin_launch;
pub mod admin_login;
pub mod admin_models;
pub mod admin_phase0;
pub mod admin_pool;
pub mod admin_refresh;
pub mod admin_routing;
pub mod admin_session_detail;
pub mod admin_sessions;
pub mod admin_sse;
pub mod admin_state;
pub mod admin_takeover;
pub use admin_account::{AdminAccount, AdminReserveStatus, AdminReserveWindow, AdminSubscription};
pub mod admin_warning;
pub mod consumption;
pub mod history_response;
pub mod native_reset;
pub mod reset_automation;
pub mod reset_credit_action;
pub mod reset_credits;
pub mod training;
pub use admin_state::{AdminState, StateBindings, StateCapabilities, StateInflight, StateMemory};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "contract-tests"), serde(deny_unknown_fields))]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub pid: u32,
    pub started_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DebugPinRequest {
    #[serde(default)]
    pub session_key: Option<String>,
    pub account_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportMode {
    Linked,
    Adopted,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CpaImportRequest {
    pub source: String,
    pub mode: ImportMode,
    #[serde(default)]
    pub dir: Option<std::path::PathBuf>,
    #[serde(default)]
    pub activate: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Read-only measured placement capacity label shared by CLI and native UI.
pub fn placement_capacity_label(tokens: u64, english: bool) -> String {
    let step = 10_u128.pow(tokens.checked_ilog10().unwrap_or(0).saturating_sub(1));
    let rounded = (u128::from(tokens) + step / 2) / step * step;
    if english {
        format!("about {rounded} tokens remaining (estimate)")
    } else if rounded >= 10_000 {
        let whole = rounded / 10_000;
        let fraction = rounded % 10_000 / 1_000;
        let amount = if fraction == 0 {
            whole.to_string()
        } else {
            format!("{whole}.{fraction}")
        };
        format!("약 {amount}만 토큰 남음 (추정)")
    } else {
        format!("약 {rounded} 토큰 남음 (추정)")
    }
}

#[cfg(test)]
mod health_contract_tests {
    use super::HealthResponse;

    #[test]
    fn health_contract_roundtrip_retains_current_wire_fields_and_order() {
        let wire =
            r#"{"ok":true,"version":"synthetic","pid":7,"started_at":"2026-10-24T00:00:00Z"}"#;
        let response: HealthResponse = serde_json::from_str(wire).unwrap();
        assert_eq!(serde_json::to_string(&response).unwrap(), wire);
        assert_eq!(response, response.clone());
    }

    #[test]
    fn health_contract_requires_every_field_and_rejects_duplicates() {
        let complete = serde_json::json!({"ok":true,"version":"synthetic","pid":7,"started_at":"2026-10-24T00:00:00Z"});
        for field in ["ok", "version", "pid", "started_at"] {
            let mut incomplete = complete.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<HealthResponse>(incomplete).is_err(),
                "accepted missing {field}"
            );
        }
        let duplicate = r#"{"ok":false,"ok":true,"version":"synthetic","pid":7,"started_at":"2026-10-24T00:00:00Z"}"#;
        assert!(serde_json::from_str::<HealthResponse>(duplicate).is_err());
    }

    #[test]
    fn health_contract_unit_strictness_rejects_unknown_fields() {
        let wire = r#"{"ok":true,"version":"synthetic","pid":7,"started_at":"2026-10-24T00:00:00Z","unexpected":true}"#;
        assert!(serde_json::from_str::<HealthResponse>(wire).is_err());
    }
}
