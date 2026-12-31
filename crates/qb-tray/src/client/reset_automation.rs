//! Future automation settings only: this transport has no preview or redemption path.
use super::{AdminClient, ClientError};
use chrono::{DateTime, Utc};
use qb_proto::reset_automation::{Change, Event, Kind, Status};
use std::collections::BTreeSet;

impl AdminClient {
    pub async fn reset_automation(&self) -> Result<Status, ClientError> {
        Self::decode_dashboard_object(
            &self
                .dashboard_bytes("/admin/v1/reset-credits/automation")
                .await?,
        )
    }

    /// Never retry a consent mutation, including an ambiguous response.
    pub async fn change_reset_automation(&self, change: &Change) -> Result<Status, ClientError> {
        let response = self
            .request(reqwest::Method::POST, "/admin/v1/reset-credits/automation")
            .json(change)
            .send()
            .await
            .map_err(ClientError::Transport)?;
        let mut response = Self::check_response(response).await?;
        const MAX: usize = 1024 * 1024;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(ClientError::Transport)? {
            if chunk.len() > MAX.saturating_sub(bytes.len()) {
                return Err(ClientError::AccountAction(
                    "리셋권 자동 사용 응답이 너무 큽니다",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Self::decode_dashboard_object(&bytes)
    }
}

/// Scheduled reminders are valid only for a currently enabled, unchanged expiry.
/// Outcome notices are emitted once even when the settings window is closed.
#[derive(Default)]
pub struct Alerts {
    seen: BTreeSet<u64>,
    active_warning: Option<Kind>,
}
impl Alerts {
    pub fn fresh(&mut self, status: &Status, now: DateTime<Utc>) -> Vec<Event> {
        let mut result = Vec::new();
        for event in status.events.iter().rev() {
            if self.seen.contains(&event.sequence) {
                continue;
            }
            if event.kind == Kind::Scheduled {
                let superseded = status
                    .events
                    .iter()
                    .any(|newer| newer.account == event.account && newer.sequence > event.sequence);
                let valid = !superseded
                    && event
                        .expires_at
                        .as_deref()
                        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
                        .is_some_and(|expiry| {
                            let left = expiry.signed_duration_since(now).num_seconds();
                            left > 300 && left <= 600
                        })
                    && status.accounts.iter().any(|account| {
                        account.id == event.account
                            && account.enabled
                            && account.allowed
                            && account.expires_at == event.expires_at
                    });
                // A future reminder may become due later. An obsolete one is never shown.
                if !valid {
                    continue;
                }
            } else if !DateTime::parse_from_rfc3339(&event.at)
                .is_ok_and(|at| (0..600).contains(&now.signed_duration_since(at).num_seconds()))
            {
                // Old history belongs in settings, not a burst of balloons on tray startup.
                continue;
            }
            self.seen.insert(event.sequence);
            result.push(event.clone());
        }
        // A broken journal may have no readable event at all. Surface any
        // continuing safety stop once even after a long tray outage.
        if let Some(kind) = status.warning
            && self.active_warning != Some(kind)
            && !result.iter().any(|e| e.kind == kind)
        {
            // 트레이 재시작이 새 차단으로 보이지 않도록 원래 시각을 보존한다.
            // 기록을 읽지 못한 경우에는 현재 시각으로 대체하지 않는다.
            let prior = status
                .events
                .iter()
                .filter(|e| e.kind == kind)
                .max_by_key(|e| e.sequence);
            result.push(prior.cloned().unwrap_or_else(|| Event {
                account: String::new(),
                sequence: status.revision,
                at: String::new(),
                expires_at: None,
                kind,
            }));
        }
        self.active_warning = status.warning;
        // Keep only identifiers still present in the bounded server history.
        self.seen.retain(|sequence| {
            status
                .events
                .iter()
                .any(|event| event.sequence == *sequence)
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qb_proto::reset_automation::Account;
    #[test]
    fn d38_timed_alert_is_once_and_never_stale_or_disabled() {
        let now = Utc::now();
        let expiry = (now + chrono::Duration::minutes(10)).to_rfc3339();
        let mut status = Status {
            revision: 1,
            accounts: vec![Account {
                id: "fake".into(),
                binding: "fake-binding".into(),
                label: "fake@example.invalid".into(),
                provider: "codex".into(),
                enabled: true,
                allowed: true,
                expires_at: Some(expiry.clone()),
            }],
            events: vec![Event {
                sequence: 1,
                at: now.to_rfc3339(),
                account: "fake".into(),
                expires_at: Some(expiry),
                kind: Kind::Scheduled,
            }],
            warning: None,
            blocked_until: None,
        };
        let mut alerts = Alerts::default();
        assert_eq!(alerts.fresh(&status, now).len(), 1);
        assert!(alerts.fresh(&status, now).is_empty());
        status.events[0].sequence = 2;
        status.accounts[0].enabled = false;
        assert!(alerts.fresh(&status, now).is_empty());
        status.accounts[0].enabled = true;
        assert!(
            alerts
                .fresh(&status, now + chrono::Duration::minutes(5))
                .is_empty()
        );
        status.events[0].kind = Kind::RapidStop;
        assert_eq!(
            alerts
                .fresh(&status, now + chrono::Duration::minutes(5))
                .len(),
            1
        );
        assert!(
            alerts
                .fresh(&status, now + chrono::Duration::minutes(6))
                .is_empty()
        );
        let mut restarted = Alerts::default();
        let later = now + chrono::Duration::days(1);
        assert!(restarted.fresh(&status, later).is_empty());
        status.warning = Some(Kind::RapidStop);
        let prior = restarted.fresh(&status, later);
        assert_eq!(prior, status.events);
        assert!(restarted.fresh(&status, later).is_empty());
        status.events.clear();
        status.warning = Some(Kind::StorageStop);
        assert!(Alerts::default().fresh(&status, later)[0].at.is_empty());
        assert_eq!(restarted.fresh(&status, later)[0].kind, Kind::StorageStop);
        assert!(restarted.fresh(&status, later).is_empty());
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use qb_proto::reset_automation::{Account, Action};
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    #[tokio::test]
    async fn d38_fake_transport_enable_and_stop_only_use_automation_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || {
            let mut status = Status {
                revision: 1,
                accounts: vec![Account {
                    id: "cx-fake".into(),
                    binding: "binding-fake".into(),
                    label: "fake@example.invalid".into(),
                    provider: "codex".into(),
                    enabled: false,
                    allowed: true,
                    expires_at: None,
                }],
                events: vec![],
                warning: None,
                blocked_until: None,
            };
            for index in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let (head_end, length) = loop {
                    let mut chunk = [0u8; 4096];
                    let n = stream.read(&mut chunk).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..end]);
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|n| n.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break (end + 4, length);
                    }
                };
                while bytes.len() < head_end + length {
                    let mut chunk = [0u8; 4096];
                    let n = stream.read(&mut chunk).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&bytes[..head_end]);
                assert!(head.starts_with(if index == 0 {
                    "GET /admin/v1/reset-credits/automation "
                } else {
                    "POST /admin/v1/reset-credits/automation "
                }));
                assert!(
                    head.to_ascii_lowercase()
                        .contains("authorization: bearer fake-admin-token")
                );
                if index > 0 {
                    let change: Change =
                        serde_json::from_slice(&bytes[head_end..head_end + length]).unwrap();
                    assert_eq!(change.revision, status.revision);
                    match (index, change.action) {
                        (
                            1,
                            Action::Enable {
                                account,
                                binding,
                                consent,
                            },
                        ) => {
                            assert_eq!(account, "cx-fake");
                            assert_eq!(binding, "binding-fake");
                            assert_eq!(consent, "I agree");
                            status.accounts[0].enabled = true;
                        }
                        (2, Action::StopAll) => {
                            status.accounts[0].enabled = false;
                            status.warning = Some(Kind::Stopped);
                        }
                        _ => panic!("unexpected automation request"),
                    }
                    status.revision += 1;
                }
                let body = serde_json::to_vec(&status).unwrap();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let client = AdminClient::new(port, "fake-admin-token").unwrap();
        let initial = client.reset_automation().await.unwrap();
        assert!(!initial.accounts[0].enabled);
        let on = client
            .change_reset_automation(&Change {
                revision: initial.revision,
                action: Action::Enable {
                    account: "cx-fake".into(),
                    binding: "binding-fake".into(),
                    consent: "I agree".into(),
                },
            })
            .await
            .unwrap();
        assert!(on.accounts[0].enabled);
        let off = client
            .change_reset_automation(&Change {
                revision: on.revision,
                action: Action::StopAll,
            })
            .await
            .unwrap();
        assert!(!off.accounts[0].enabled);
        assert_eq!(off.warning, Some(Kind::Stopped));
        worker.join().unwrap();
    }
}
