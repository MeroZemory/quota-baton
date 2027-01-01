//! Bounded, request-local evidence. Neither an account snapshot nor upstream
//! error text is ever serialized into the launch response or log.
use crate::accounts::{Health, UserState};
use crate::bindings::{Candidate, LaunchEntitlements, selection_diagnostics::Rejections};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[cfg(windows)]
pub fn korean() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: no parameters; zero/unknown falls back to English.
    (unsafe { GetUserDefaultUILanguage() } & 0x3ff) == 0x12
}

#[cfg(not(windows))]
pub fn korean() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|s| !s.is_empty())
        .is_some_and(|s| {
            s.split(['_', '-', '.', '@'])
                .next()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("ko"))
        })
}

fn text(ko: bool, en: &'static str, kr: &'static str) -> &'static str {
    if ko { kr } else { en }
}

pub(crate) fn summary(code: &str, ko: bool) -> Option<&'static str> {
    Some(match code {
        "invalid_launch" => text(
            ko,
            "Check your launch options and try again.",
            "실행 옵션을 확인한 뒤 다시 시도하세요.",
        ),
        "launch_unavailable" => text(
            ko,
            "Codex could not start or resume. Check account status and retry.",
            "Codex를 시작하거나 재개할 수 없습니다. 계정 상태를 확인하고 다시 시도하세요.",
        ),
        "model_move_consent_required" => text(
            ko,
            "The current account cannot use this model. Choose another model or allow a move with --account or --move-for-model.",
            "기존 계정에서 요청한 모델을 사용할 수 없습니다. 모델을 바꾸거나 --account 또는 --move-for-model로 이동을 허용하세요.",
        ),
        "model_not_supported" => text(
            ko,
            "The session account does not support this model. Switch models or retry with --move-for-model.",
            "이 세션의 계정은 요청한 모델을 지원하지 않습니다. 모델을 바꾸거나 --move-for-model로 다시 실행하세요.",
        ),
        "launch_capacity" => text(
            ko,
            "Close unused launches and try again. The launch limit has been reached.",
            "실행 연결 수가 한도에 도달했습니다. 사용하지 않는 실행을 종료하고 다시 시도하세요.",
        ),
        "launch_store_error" => text(
            ko,
            "Could not read or save the launch state. Check the core log.",
            "실행 정보를 읽거나 저장하지 못했습니다. 코어 로그를 확인하세요.",
        ),
        _ => return None,
    })
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    rows: Vec<Row>,
    cause: Option<Cause>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cause {
    Busy,
    Changed,
    Guard,
    Policy,
    Catalog,
    Timeout,
    Unknown,
    Draining,
    Admission,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    plan: Option<String>,
    gate: Gate,
    until: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Gate {
    Login,
    Credentials,
    Paused,
    Disabled,
    Drain,
    Limit,
    Cooling,
    Payment,
    Reserve {
        weekly: bool,
        floor: u8,
        left: Option<f64>,
    },
    Catalog,
    Model,
    Strict,
    Retry,
    Outside,
    OutsideUnknown,
    Guard,
    Preference,
    Admission,
    Internal,
    Pending,
}

fn safe_id(id: &str) -> bool {
    id.strip_prefix("cx-")
        .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn known_plan(plan: &str) -> bool {
    matches!(
        plan,
        "free"
            | "plus"
            | "pro"
            | "prolite"
            | "team"
            | "business"
            | "enterprise"
            | "edu"
            | "go"
            | "max"
    )
}

fn local(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S %:z")
        .to_string()
}

impl Report {
    pub(crate) fn observe(
        runtime: &crate::account_runtime::AccountRuntime,
        sources: &[Candidate],
        excluded: &Rejections,
        model: Option<&str>,
        catalogs: Option<&LaunchEntitlements>,
        bound: Option<&str>,
    ) -> Self {
        let now = Utc::now();
        let rows = sources
            .iter()
            .take(crate::catalog::MAX_ACCOUNTS)
            .map(|c| {
                let a = &c.account;
                let mut until = None;
                let gate = if a.user_state == UserState::Disabled {
                    Gate::Disabled
                } else if a.user_state == UserState::Paused {
                    Gate::Paused
                } else if matches!(a.health, Health::NeedsRelogin { .. }) {
                    Gate::Login
                } else if a.drain && bound != Some(a.id.as_str()) {
                    Gate::Drain
                } else if let Some(t) = a.payment_until.filter(|t| *t > now) {
                    until = Some(t);
                    Gate::Payment
                } else if let Some(b) = a.reserve_block(c.quota.as_ref(), now) {
                    until = b.reset_at.filter(|t| *t > now);
                    Gate::Reserve {
                        weekly: b.weekly,
                        floor: b.reserve,
                        left: b.crossed().then_some(b.remaining).flatten(),
                    }
                } else if let Some(t) = runtime.model_limited_until(a, model, now) {
                    until = Some(t);
                    Gate::Limit
                } else if let Health::Cooling { until: t, .. } = a.health
                    && !a.eligible_at(model, now)
                {
                    until = Some(t);
                    Gate::Cooling
                } else if let Some(g) = excluded.get(&a.id) {
                    Gate::from_key(g)
                } else if let Some(catalogs) = catalogs {
                    match catalogs.get(&a.id) {
                        None => Gate::Catalog,
                        Some(menu) if model.is_some_and(|m| !menu.contains(m)) => Gate::Model,
                        _ => Gate::Internal,
                    }
                } else {
                    Gate::Pending
                };
                Row {
                    id: if safe_id(&a.id) {
                        a.id.clone()
                    } else {
                        String::new()
                    },
                    plan: a.plan.clone().filter(|p| known_plan(p)),
                    gate,
                    until,
                }
            })
            .collect();
        Self {
            rows,
            cause: catalogs.is_none().then_some(Cause::Catalog),
        }
    }

    pub(crate) fn reject(&mut self, id: &str, gate: &str) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id)
            && matches!(row.gate, Gate::Internal | Gate::Pending)
        {
            row.gate = Gate::from_key(gate);
        }
    }
    pub(crate) fn fail(&mut self, cause: Cause) {
        self.cause = Some(cause);
    }

    fn render(&self, ko: bool, output: &mut String) {
        let t = |a, b| text(ko, a, b);
        if let Some(cause) = self.cause {
            output.push('\n');
            output.push_str(match cause {
                Cause::Busy => t(
                    "This session is still busy. Wait for the active request or socket to close.",
                    "이 세션에 요청이나 연결이 남아 있습니다. 종료 후 다시 시도하세요.",
                ),
                Cause::Changed => t(
                    "The session assignment changed. Retry.",
                    "대화의 배정 계정이 바뀌었습니다. 다시 시도하세요.",
                ),
                Cause::Guard => t(
                    "Automatic moves are temporarily blocked. Check move protection in the tray.",
                    "자동 이동이 일시 차단됐습니다. 트레이에서 이동 보호 상태를 확인하세요.",
                ),
                Cause::Policy => t(
                    "Check the session’s account policy before retrying.",
                    "대화의 계정 고정·이동 정책을 확인하세요.",
                ),
                Cause::Catalog => t(
                    "Model verification did not complete. Retry after the model list refreshes.",
                    "모델 확인이 완료되지 않았습니다. 모델 목록 갱신 후 다시 시도하세요.",
                ),
                Cause::Timeout => t(
                    "The launch deadline expired. Check the session before retrying.",
                    "실행 대기 시간이 지났습니다. 세션 상태를 확인한 후 다시 시도하세요.",
                ),
                Cause::Unknown => t(
                    "Session metadata unavailable. Check the resume ID.",
                    "대화 정보를 확인할 수 없습니다. 재개할 대화 ID를 확인하세요.",
                ),
                Cause::Draining => t(
                    "The core is shutting down. Retry after it restarts.",
                    "코어가 종료 중입니다. 재시작 후 다시 시도하세요.",
                ),
                Cause::Admission => t(
                    "The final account check failed. Refresh usage and retry.",
                    "마지막 계정 검사에서 거절됐습니다. 사용량을 새로 고친 뒤 다시 시도하세요.",
                ),
            });
        }
        for row in &self.rows {
            let id = if safe_id(&row.id) { &row.id } else { "?" };
            let _ = write!(output, "\n{id}");
            if let Some(p) = row.plan.as_deref().filter(|p| known_plan(p)) {
                let _ = write!(output, " ({p})");
            }
            let (gate, hint) = row.gate.label(ko);
            let _ = write!(output, " [gate={gate}] {hint}");
            if let Some(at) = row.until {
                let _ = write!(output, " · {}", local(at));
            }
        }
        if self
            .rows
            .iter()
            .all(|r| matches!(r.gate, Gate::Login | Gate::Credentials))
            && self.cause.is_none()
        {
            output.push_str("\nquota-baton accounts login codex --no-browser");
        }
    }
}

impl Gate {
    fn from_key(key: &str) -> Self {
        match key {
            "needs_relogin" => Self::Login,
            "selection_credentials" | "credentials" => Self::Credentials,
            "runtime_unavailable" | "runtime_eligibility_or_cooling" => Self::Cooling,
            "strict_anchor" => Self::Strict,
            "drain" => Self::Drain,
            "catalog_entitlement" => Self::Model,
            "retry_exclusion" => Self::Retry,
            "outside_use_destination" => Self::Outside,
            "outside_use_state_unknown" => Self::OutsideUnknown,
            "return_guard" | "move_guard" => Self::Guard,
            "placement_gate"
            | "placement_room_partition"
            | "placement_pacing"
            | "placement_load_partition"
            | "overload_target_partition" => Self::Preference,
            "admission" => Self::Admission,
            _ => Self::Internal,
        }
    }
    fn label(self, ko: bool) -> (&'static str, String) {
        let t = |a, b| text(ko, a, b);
        let (key, hint) = match self {
            Self::Login => (
                "needs_relogin",
                t(
                    "Sign in again from the tray.",
                    "트레이에서 다시 로그인하세요.",
                ),
            ),
            Self::Credentials => (
                "selection_credentials",
                t(
                    "Cannot read sign-in data. Check login in the tray.",
                    "로그인 정보를 읽을 수 없습니다. 트레이에서 로그인 상태를 확인하세요.",
                ),
            ),
            Self::Paused => (
                "paused",
                t(
                    "Paused. Resume in the tray.",
                    "일시 정지됨. 트레이에서 재개하세요.",
                ),
            ),
            Self::Disabled => (
                "disabled",
                t(
                    "Disabled. Enable in the tray.",
                    "비활성 상태입니다. 트레이에서 켜세요.",
                ),
            ),
            Self::Drain => (
                "drain",
                t(
                    "Not accepting new sessions. Check drain settings.",
                    "새 세션 배정 중지 설정을 확인하세요.",
                ),
            ),
            Self::Limit => (
                "limit",
                t(
                    "Usage limit reached. Wait for the reset.",
                    "사용 한도에 도달했습니다. 초기화를 기다리세요.",
                ),
            ),
            Self::Payment => (
                "payment",
                t(
                    "Check billing status before retrying.",
                    "결제 상태를 확인하세요.",
                ),
            ),
            Self::Cooling => (
                "runtime_unavailable",
                t(
                    "Temporarily unavailable. Refresh and retry.",
                    "일시적으로 사용 불가합니다. 새로 고친 뒤 다시 시도하세요.",
                ),
            ),
            Self::Reserve {
                weekly,
                floor,
                left,
            } => {
                let window = if weekly { "7d" } else { "5h" };
                let msg = match left.filter(|x| (0.0..=100.0).contains(x)) {
                    Some(x) if ko => format!(
                        "{window} 남은 양 {x}% · 보존 기준 {floor}%. 초기화를 기다리거나 설정에서 보존 기준을 낮추세요."
                    ),
                    Some(x) => format!(
                        "{window} remaining {x}% · reserve {floor}%. Wait for reset or lower the reserve in Settings."
                    ),
                    None if ko => format!(
                        "{window} 보존 기준 {floor}%를 확인할 최신 사용량이 없습니다. 새로 고침하세요."
                    ),
                    None => format!("Refresh usage to verify the {window} reserve of {floor}%."),
                };
                return ("reserve", msg);
            }
            Self::Catalog => (
                "catalog_lookup",
                t(
                    "Model list unavailable. Refresh and retry.",
                    "모델 목록을 확인하지 못했습니다. 갱신 후 다시 시도하세요.",
                ),
            ),
            Self::Model => (
                "catalog_entitlement",
                t(
                    "Requested model unavailable. Choose another model.",
                    "이 계정에서 사용할 수 없는 모델입니다. 다른 모델을 선택하세요.",
                ),
            ),
            Self::Strict => (
                "strict_anchor",
                t(
                    "Check which account is pinned to the session.",
                    "대화에 고정한 계정을 확인하세요.",
                ),
            ),
            Self::Outside => (
                "outside_use_destination",
                t(
                    "Account in use elsewhere. Retry later.",
                    "다른 곳에서 사용 중입니다. 나중에 다시 시도하세요.",
                ),
            ),
            Self::OutsideUnknown => (
                "outside_use_state_unknown",
                t(
                    "Cannot tell whether this account is in use elsewhere.",
                    "다른 곳에서 사용 중인지 확인할 수 없는 계정입니다.",
                ),
            ),
            Self::Retry => (
                "retry_exclusion",
                t(
                    "Excluded from this retry. Retry later.",
                    "이번 재시도에서 제외됐습니다. 잠시 후 다시 시도하세요.",
                ),
            ),
            Self::Guard => (
                "move_guard",
                t(
                    "Check automatic move protection.",
                    "자동 이동 보호 상태를 확인하세요.",
                ),
            ),
            Self::Preference => (
                "placement",
                t(
                    "Another account took priority. Retry after refreshing usage.",
                    "다른 계정이 우선 배정 대상입니다. 사용량 갱신 후 다시 시도하세요.",
                ),
            ),
            Self::Admission => (
                "admission",
                t(
                    "Account check failed. Refresh and retry.",
                    "계정 검사를 통과하지 못했습니다. 갱신 후 다시 시도하세요.",
                ),
            ),
            Self::Pending => ("pending", t("Check incomplete.", "확인 미완료.")),
            Self::Internal => (
                "internal",
                t(
                    "No account exclusion recorded. Check the launch error and core log.",
                    "기록된 계정 제외 사유가 없습니다. 실행 오류와 코어 로그를 확인하세요.",
                ),
            ),
        };
        (key, hint.into())
    }
}

// The launcher treats the HTTP body as untrusted. Only typed fields can
// contribute to output, never the remote message, URL or arbitrary reason.
pub fn admin_message(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 16 * 1024 {
        return None;
    }
    let body: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let error = body.get("error")?;
    let ko = korean();
    let mut message = summary(error.get("code")?.as_str()?, ko)?.to_owned();
    if let Some(value) = error.get("diagnostics")
        && let Ok(report) = serde_json::from_value::<Report>(value.clone())
        && report.rows.len() <= crate::catalog::MAX_ACCOUNTS
    {
        report.render(ko, &mut message);
    }
    if error.get("reason").and_then(|v| v.as_str()) == Some("model_limited")
        && let Some(at) = error
            .get("reset_at")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
    {
        let _ = write!(
            message,
            "\n{} {}",
            text(
                ko,
                "Earliest known model reset",
                "확인된 가장 이른 모델 한도 초기화"
            ),
            local(at)
        );
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_typed_fields_reach_output_in_both_languages() {
        let at = Utc::now() + chrono::Duration::hours(3);
        let row = Row {
            id: "cx-abcdef".into(),
            plan: Some("plus".into()),
            gate: Gate::Reserve {
                weekly: true,
                floor: 70,
                left: Some(70.),
            },
            until: Some(at),
        };
        let report = Report {
            rows: vec![row],
            cause: Some(Cause::Guard),
        };
        for ko in [false, true] {
            let mut message = String::new();
            report.render(ko, &mut message);
            for part in [
                "cx-abcdef",
                "plus",
                "7d",
                "70%",
                &local(at),
                if ko { "보존 기준" } else { "reserve" },
            ] {
                assert!(message.contains(part));
            }
        }
        let mut body = serde_json::json!({"error":{"code":"launch_unavailable","message":"private","diagnostics":report}});
        body["error"]["diagnostics"]["rows"][0]["plan"] = "private".into();
        body["error"]["diagnostics"]["rows"][0]["id"] = "private".into();
        let msg = admin_message(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert!(!msg.contains("private"));
        assert!(msg.contains("gate=reserve"));
        assert!(admin_message(&vec![b' '; 16385]).is_none());
    }
}
