// Included inside quota::tests; every credential and upstream is synthetic.
#[cfg(debug_assertions)]
mod d38_reset_automation_tests {
    use super::*;
    use crate::{admin, http, local_secrets::LocalSecrets};
    use qb_proto::reset_automation::{Action, Change, Kind, Status};
    use serde_json::Value;

    const DETAILS: &str = "/backend-api/wham/rate-limit-reset-credits";
    const USAGE: &str = "/backend-api/wham/usage";
    const CONSUME: &str = "/backend-api/wham/rate-limit-reset-credits/consume";

    async fn fixture() -> Fixture {
        fixture_count(1).await
    }

    async fn fixture_count(count: usize) -> Fixture {
        let f = Fixture::new(count).await;
        assert!(
            reqwest::Url::parse(&f.fake.url)
                .unwrap()
                .host_str()
                .unwrap()
                .parse::<std::net::IpAddr>()
                .unwrap()
                .is_loopback()
        );
        let tokens = f
            .relay
            .quota
            .tokens
            .lock()
            .unwrap()
            .clone()
            .with_token_endpoint(
                Provider::Codex,
                format!("{}/synthetic-oauth/codex", f.fake.url),
            )
            .with_token_endpoint(
                Provider::Claude,
                format!("{}/synthetic-oauth/claude", f.fake.url),
            );
        f.relay.quota.set_tokens(tokens);
        f
    }

    fn details(at: chrono::DateTime<Utc>, id: &str, applied: bool) -> Value {
        json!({"available_count":if applied {0} else {1},"credits":[{
            "id":id,"reset_type":"codex_rate_limits",
            "status":if applied {"redeemed"} else {"available"},
            "granted_at":"2020-01-01T00:00:00Z","expires_at":at.to_rfc3339()}]})
    }

    fn usage(primary: u64, secondary: u64) -> Value {
        json!({"rate_limit":{"primary_window":{"used_percent":primary,
            "limit_window_seconds":18000,"reset_at":4070908800_i64},
            "secondary_window":{"used_percent":secondary,
            "limit_window_seconds":604800,"reset_at":4070908800_i64}}})
    }

    fn queue(f: &Fixture, values: impl IntoIterator<Item = Value>) {
        for value in values {
            f.fake.state.push(ScriptedResponse::json(
                reqwest::StatusCode::OK,
                value.to_string(),
            ));
        }
    }

    async fn enable(f: &Fixture) -> Status {
        enable_id(f, &f.ids[0]).await
    }

    async fn enable_id(f: &Fixture, id: &str) -> Status {
        let status = f.relay.quota.automation_status().await.unwrap();
        let account = status.accounts.iter().find(|a| a.id == id).unwrap();
        f.relay
            .quota
            .change_automation(Change {
                revision: status.revision,
                action: Action::Enable {
                    account: account.id.clone(),
                    binding: account.binding.clone(),
                    consent: "동의합니다".into(),
                },
            })
            .await
            .unwrap()
    }

    async fn stop(f: &Fixture, all: bool) {
        let status = f.relay.quota.automation_status().await.unwrap();
        f.relay
            .quota
            .change_automation(Change {
                revision: status.revision,
                action: if all {
                    Action::StopAll
                } else {
                    Action::Disable {
                        account: f.ids[0].clone(),
                    }
                },
            })
            .await
            .unwrap();
    }

    async fn schedule(f: &Fixture, now: chrono::DateTime<Utc>) {
        enable(f).await;
        queue(
            f,
            [details(
                now + chrono::Duration::seconds(600),
                "pinned",
                false,
            )],
        );
        f.relay.quota.test_automation_tick(now).await;
        let status = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(status.events[0].kind, Kind::Scheduled);
        assert_eq!(paths(f), vec![(reqwest::Method::GET, DETAILS.to_owned())]);
    }

    fn paths(f: &Fixture) -> Vec<(reqwest::Method, String)> {
        f.fake
            .state
            .requests()
            .into_iter()
            .map(|r| {
                assert!(
                    matches!(r.path_and_query.as_str(), DETAILS | USAGE | CONSUME),
                    "unexpected upstream path: {}",
                    r.path_and_query
                );
                (r.method, r.path_and_query)
            })
            .collect()
    }

    fn posts(f: &Fixture) -> usize {
        paths(f)
            .iter()
            .filter(|(method, _)| method == reqwest::Method::POST)
            .count()
    }

    fn fresh_poller(f: &Fixture) -> Arc<UsagePoller> {
        let old = &f.relay.quota;
        let mut config = Config::default();
        config.upstream.codex_usage_base = f.fake.url.clone();
        config.upstream.claude_usage_base = f.fake.url.clone();
        UsagePoller::new(
            old.store.clone(),
            old.runtime.clone(),
            old.obs.clone(),
            old.client.clone(),
            old.tokens.lock().unwrap().clone(),
            &config,
        )
    }

    async fn manual_use(f: &Fixture, id: &str, expiry: chrono::DateTime<Utc>) {
        queue(f, [details(expiry, "manual", false), usage(50, 50)]);
        let preview = f.relay.quota.preview_reset_credit(id).await.unwrap();
        queue(
            f,
            [
                details(expiry, "manual", false),
                usage(50, 50),
                json!({"code":"reset","windows_reset":2}),
                details(expiry, "manual", true),
                usage(0, 0),
            ],
        );
        let result = f
            .relay
            .quota
            .commit_reset_credit(
                id.to_owned(),
                qb_proto::reset_credit_action::ResetCreditCommitRequest {
                    preview_token: preview.preview_token,
                    confirm: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.outcome,
            qb_proto::reset_credit_action::ResetCreditOutcome::Reset
        );
        assert!(!result.refresh_failed);
    }

    #[tokio::test]
    async fn first_observation_with_six_minutes_left_does_not_create_late_notice() {
        let f = fixture().await;
        let now = Utc::now();
        let expiry = now + chrono::Duration::seconds(360);
        enable(&f).await;
        queue(&f, [details(expiry, "late", false)]);
        f.relay.quota.test_automation_tick(now).await;
        assert!(
            !f.relay
                .quota
                .automation_status()
                .await
                .unwrap()
                .events
                .iter()
                .any(|event| event.kind == Kind::Scheduled)
        );
        // If the implementation performs another read it still cannot spend.
        queue(&f, [details(expiry, "late", false), usage(50, 50)]);
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(61))
            .await;
        assert_eq!(posts(&f), 0);
    }

    #[tokio::test]
    async fn manual_success_retires_only_its_own_scheduled_credit_without_a_second_post() {
        use sha2::{Digest, Sha256};
        let steps = |q: &UsagePoller| {
            q.automation
                .scheduled_steps
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        for (once, matching) in [(true, true), (false, true), (true, false), (false, false)] {
            let f = fixture().await;
            let q = &f.relay.quota;
            let now = Utc::now();
            let expiry = now + chrono::Duration::minutes(10);
            let grant = if matching { "manual" } else { "different" };
            if once {
                let s = q.automation_status().await.unwrap();
                let a = &s.accounts[0];
                q.change_automation(Change {
                    revision: s.revision,
                    action: Action::EnableOnce {
                        account: a.id.clone(),
                        binding: a.binding.clone(),
                        consent: "동의합니다".into(),
                        grant_sha256: format!("{:x}", Sha256::digest(grant.as_bytes())),
                        expires_at: expiry.to_rfc3339(),
                    },
                })
                .await
                .unwrap();
            } else {
                enable(&f).await;
            }
            let mut scheduled = details(expiry, grant, false);
            if !once {
                scheduled["available_count"] = json!(2);
                scheduled["credits"].as_array_mut().unwrap().push(
                    details(expiry + chrono::Duration::days(1), "later", false)["credits"][0]
                        .clone(),
                );
            }
            queue(&f, [scheduled]);
            q.test_automation_tick(now).await;
            assert_eq!(
                q.automation_status().await.unwrap().events[0].kind,
                Kind::Scheduled
            );
            manual_use(&f, &f.ids[0], expiry).await;
            let after = q.automation_status().await.unwrap();
            assert_eq!(after.accounts[0].enabled, !(once && matching));
            let before = paths(&f).len();
            assert_eq!(steps(q), 0);
            if matching {
                q.test_automation_tick(expiry - chrono::Duration::minutes(5))
                    .await;
                assert_eq!(steps(q), 0);
            }
            let restarted = fresh_poller(&f);
            restarted
                .test_automation_tick(now + chrono::Duration::seconds(301))
                .await;
            restarted
                .test_automation_tick(expiry - chrono::Duration::seconds(1))
                .await;
            // 다른 장을 수동 사용했을 때만 예약이 실제로 실행되어 RapidStop에 걸린다.
            assert_eq!(steps(&restarted), usize::from(!matching));
            assert_eq!(paths(&f).len(), before);
            assert_eq!(posts(&f), 1);
            let status = restarted.automation_status().await.unwrap();
            assert_eq!(status.warning, (!matching).then_some(Kind::RapidStop));
            assert_eq!(status.accounts[0].enabled, matching && !once);
            // 늦게 갱신된 목록에서 방금 쓴 장이 다시 보이더라도 재확인하지 않는다.
            queue(&f, [details(expiry, "manual", false)]);
            assert_eq!(
                restarted.preview_reset_credit(&f.ids[0]).await,
                Err(crate::reset_credits::Error::Stale)
            );
            assert_eq!(posts(&f), 1);
        }
    }

    #[tokio::test]
    async fn manual_proof_before_a_restart_retires_the_plan_before_dispatch() {
        for interrupted in [false, true] {
            let f = fixture().await;
            let q = &f.relay.quota;
            let now = Utc::now();
            let expiry = now + chrono::Duration::minutes(10);
            let id = &f.ids[0];
            enable(&f).await;
            queue(&f, [details(expiry, "manual", false)]);
            q.test_automation_tick(now).await;
            let file = f._root.path().join("state/reset-credits/automation.json");
            let scheduled = std::fs::read(&file).unwrap();
            if interrupted {
                // 성공 기록 저장과 예약 정리 사이의 중단을 재현한다.
                manual_use(&f, id, expiry).await;
                std::fs::write(&file, &scheduled).unwrap();
            } else {
                queue(&f, [details(expiry, "manual", false), usage(50, 50)]);
                let preview = q.preview_reset_credit(id).await.unwrap();
                queue(
                    &f,
                    [
                        details(expiry, "manual", false),
                        usage(50, 50),
                        json!({}),
                        details(expiry, "manual", true),
                    ],
                );
                let result = q
                    .commit_reset_credit(
                        id.clone(),
                        qb_proto::reset_credit_action::ResetCreditCommitRequest {
                            preview_token: preview.preview_token,
                            confirm: true,
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    result.outcome,
                    qb_proto::reset_credit_action::ResetCreditOutcome::Unknown
                );
                queue(&f, [details(expiry, "manual", true)]);
                q.refresh_reset_credits(id).await.unwrap();
                assert_ne!(std::fs::read(&file).unwrap(), scheduled);
            }
            let before = paths(&f);
            let restarted = fresh_poller(&f);
            restarted
                .test_automation_tick(now + chrono::Duration::seconds(301))
                .await;
            assert_eq!(
                restarted
                    .automation
                    .scheduled_steps
                    .load(std::sync::atomic::Ordering::Relaxed),
                0
            );
            assert_eq!(paths(&f), before);
            assert_eq!(posts(&f), 1);
            let status = restarted.automation_status().await.unwrap();
            assert_eq!(status.warning, None);
            assert!(status.accounts[0].enabled);
            let book: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            assert!(book["enabled"][id]["plan"].is_null());
            // ID가 같더라도 만료가 다르면 동일 장으로 단정해 보호를 해제하지 않는다.
            let mut other: Value = serde_json::from_slice(&scheduled).unwrap();
            let different = expiry - chrono::Duration::seconds(15);
            other["enabled"][id]["expires"] = json!(different);
            other["enabled"][id]["plan"]["expires"] = json!(different);
            std::fs::write(&file, serde_json::to_vec(&other).unwrap()).unwrap();
            restarted
                .test_automation_tick(now + chrono::Duration::seconds(301))
                .await;
            assert_eq!(
                restarted.automation_status().await.unwrap().warning,
                Some(Kind::RapidStop)
            );
            assert_eq!(paths(&f), before);
            q.store.set_quota_policy(
                id,
                crate::config::QuotaPolicy {
                    boost_expiry: true,
                    ..Default::default()
                },
            );
            queue(&f, [details(expiry, "manual", false)]);
            restarted.poll_boost_inventory(id).await;
            assert!(
                restarted
                    .boost_deadline(&f.account(0), Utc::now())
                    .is_none()
            );
            assert_eq!(posts(&f), 1);
        }
    }

    #[tokio::test]
    async fn spent_codex_grant_remains_blocked_across_a_different_terminal_request() {
        let f = fixture().await;
        let q = &f.relay.quota;
        let expiry = Utc::now() + chrono::Duration::hours(3);
        let id = &f.ids[0];
        manual_use(&f, id, expiry).await;
        let other = details(expiry, "second", false);
        queue(&f, [other.clone(), usage(50, 50)]);
        let preview = q.preview_reset_credit(id).await.unwrap();
        queue(
            &f,
            [
                other.clone(),
                usage(50, 50),
                json!({"code":"nothing_to_reset","windows_reset":0}),
                other,
            ],
        );
        let result = q
            .commit_reset_credit(
                id.clone(),
                qb_proto::reset_credit_action::ResetCreditCommitRequest {
                    preview_token: preview.preview_token,
                    confirm: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.outcome,
            qb_proto::reset_credit_action::ResetCreditOutcome::NothingToReset
        );
        assert_eq!(posts(&f), 2);
        let restarted = fresh_poller(&f);
        queue(&f, [details(expiry, "manual", false)]);
        assert_eq!(
            restarted.preview_reset_credit(id).await,
            Err(crate::reset_credits::Error::Stale)
        );
        assert_eq!(posts(&f), 2);
    }

    #[tokio::test]
    async fn manual_use_on_other_account_after_warning_stops_due_automatic_use() {
        let f = fixture_count(2).await;
        let now = Utc::now();
        schedule(&f, now).await;
        manual_use(&f, &f.ids[1], now + chrono::Duration::days(1)).await;
        assert_eq!(posts(&f), 1);
        let count = paths(&f).len();
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(301))
            .await;
        let status = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(status.warning, Some(Kind::RapidStop));
        assert!(status.accounts.iter().all(|account| !account.enabled));
        assert_eq!(paths(&f).len(), count);
    }

    #[tokio::test]
    async fn stop_all_during_final_read_prevents_consumption_after_release() {
        for pause_usage in [false, true] {
            let f = fixture().await;
            let now = Utc::now();
            schedule(&f, now).await;
            queue(
                &f,
                [
                    details(now + chrono::Duration::seconds(600), "pinned", false),
                    usage(50, 50),
                ],
            );
            let (mut arrived, mut release) = f.fake.state.pause_next_response();
            let poller = f.relay.quota.clone();
            let ticking = tokio::spawn(async move {
                poller
                    .test_automation_tick(now + chrono::Duration::seconds(301))
                    .await;
            });
            tokio::time::timeout(Duration::from_secs(5), arrived)
                .await
                .unwrap()
                .unwrap();
            if pause_usage {
                let (next_arrived, next_release) = f.fake.state.pause_next_response();
                release.send(()).unwrap();
                arrived = next_arrived;
                release = next_release;
                tokio::time::timeout(Duration::from_secs(5), arrived)
                    .await
                    .unwrap()
                    .unwrap();
            }
            let requests = f.fake.state.requests();
            assert_eq!(
                requests.last().unwrap().path_and_query,
                if pause_usage { USAGE } else { DETAILS }
            );
            stop(&f, true).await;
            release.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), ticking)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(posts(&f), 0);
            assert!(
                f.relay
                    .quota
                    .automation_status()
                    .await
                    .unwrap()
                    .accounts
                    .iter()
                    .all(|account| !account.enabled)
            );
        }
    }

    #[tokio::test]
    async fn corrupt_automation_storage_does_not_block_explicit_manual_use() {
        let f = fixture().await;
        enable(&f).await;
        let path = f._root.path().join("state/reset-credits/automation.json");
        std::fs::write(path, b"{corrupt synthetic automation state").unwrap();
        manual_use(&f, &f.ids[0], Utc::now() + chrono::Duration::days(1)).await;
        assert_eq!(posts(&f), 1);
        let status = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(status.warning, Some(Kind::StorageStop));
        assert!(status.accounts.iter().all(|account| !account.enabled));
    }

    #[tokio::test]
    async fn simultaneous_due_accounts_receive_only_one_global_send_approval() {
        let f = fixture_count(2).await;
        let now = Utc::now();
        let expiry = now + chrono::Duration::seconds(600);
        for id in &f.ids {
            enable_id(&f, id).await;
        }
        queue(
            &f,
            [
                details(expiry, "pinned", false),
                details(expiry, "pinned", false),
            ],
        );
        f.relay.quota.test_automation_tick(now).await;
        let scheduled = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(
            scheduled
                .events
                .iter()
                .filter(|event| event.kind == Kind::Scheduled)
                .count(),
            2
        );
        // Both accounts see the same synthetic facts. A response valid for both
        // read endpoints makes request interleaving irrelevant to the script.
        let mut reply = details(expiry, "pinned", false);
        reply["rate_limit"] = usage(50, 50)["rate_limit"].clone();
        reply["code"] = json!("reset");
        reply["windows_reset"] = json!(2);
        queue(&f, std::iter::repeat_n(reply, 12));
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(301))
            .await;
        assert_eq!(posts(&f), 1);
        let status = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(status.warning, Some(Kind::RapidStop));
        assert!(status.accounts.iter().all(|account| !account.enabled));
    }

    #[tokio::test]
    async fn default_off_does_not_even_fetch_inventory() {
        let f = fixture().await;
        let status = f.relay.quota.automation_status().await.unwrap();
        assert!(!status.accounts[0].enabled);
        f.relay.quota.test_automation_tick(Utc::now()).await;
        assert!(paths(&f).is_empty());
    }

    #[tokio::test]
    async fn exact_consent_current_binding_and_revision_are_required() {
        let f = fixture().await;
        let status = f.relay.quota.automation_status().await.unwrap();
        let account = &status.accounts[0];
        for consent in ["", "true", "동의", "동의합니다 ", "I Agree"] {
            assert!(
                f.relay
                    .quota
                    .change_automation(Change {
                        revision: status.revision,
                        action: Action::Enable {
                            account: account.id.clone(),
                            binding: account.binding.clone(),
                            consent: consent.into()
                        },
                    })
                    .await
                    .is_err()
            );
        }
        assert!(
            f.relay
                .quota
                .change_automation(Change {
                    revision: status.revision,
                    action: Action::Enable {
                        account: account.id.clone(),
                        binding: "stale-binding".into(),
                        consent: "I agree".into()
                    },
                })
                .await
                .is_err()
        );
        let enabled = enable(&f).await;
        assert!(enabled.accounts[0].enabled);
        for action in [
            Action::Disable {
                account: account.id.clone(),
            },
            Action::Enable {
                account: account.id.clone(),
                binding: account.binding.clone(),
                consent: "I agree".into(),
            },
        ] {
            assert!(
                f.relay
                    .quota
                    .change_automation(Change {
                        revision: status.revision,
                        action,
                    })
                    .await
                    .is_err()
            );
        }
        assert!(
            f.relay
                .quota
                .change_automation(Change {
                    revision: status.revision,
                    action: Action::StopAll
                })
                .await
                .is_ok()
        );
        assert!(
            f.relay
                .quota
                .automation_status()
                .await
                .unwrap()
                .accounts
                .iter()
                .all(|account| !account.enabled)
        );
        assert!(paths(&f).is_empty());
    }

    #[tokio::test]
    async fn ten_minute_warning_then_five_minute_revalidation_consumes_one_pinned_credit() {
        let f = fixture().await;
        let before = f.account(0);
        let now = Utc::now();
        let expiry = now + chrono::Duration::seconds(600);
        schedule(&f, now).await;
        // A nearly full 5h window does not erase useful recovery of the 7d window.
        queue(
            &f,
            [
                details(expiry, "pinned", false),
                usage(1, 50),
                json!({"code":"reset","windows_reset":2}),
                details(expiry, "pinned", true),
                usage(0, 0),
            ],
        );
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(301))
            .await;
        assert_eq!(
            paths(&f),
            vec![
                (reqwest::Method::GET, DETAILS.into()),
                (reqwest::Method::GET, DETAILS.into()),
                (reqwest::Method::GET, USAGE.into()),
                (reqwest::Method::POST, CONSUME.into()),
                (reqwest::Method::GET, DETAILS.into()),
                (reqwest::Method::GET, USAGE.into())
            ]
        );
        let requests = f.fake.state.requests();
        let post = requests
            .iter()
            .find(|r| r.method == reqwest::Method::POST)
            .unwrap();
        let body: Value = serde_json::from_slice(&post.body).unwrap();
        assert_eq!(body["credit_id"], "pinned");
        assert_eq!(
            f.relay.quota.automation_status().await.unwrap().events[0].kind,
            Kind::Used
        );
        assert_eq!(f.account(0).user_state, before.user_state);
        assert_eq!(f.account(0).drain, before.drain);
        assert_eq!(f.account(0).identity, before.identity);
    }

    #[tokio::test]
    async fn one_shot_only_uses_the_named_grant_and_never_a_successor() {
        use sha2::{Digest, Sha256};
        for case in ["normal", "other_id", "other_expiry", "replaced", "expired"] {
            let f = fixture().await;
            let q = &f.relay.quota;
            let now = Utc::now();
            let expiry = now + chrono::Duration::minutes(10);
            let later = expiry + chrono::Duration::days(2);
            let status = q.automation_status().await.unwrap();
            let a = &status.accounts[0];
            q.change_automation(Change {
                revision: status.revision,
                action: Action::EnableOnce {
                    account: a.id.clone(),
                    binding: a.binding.clone(),
                    consent: "동의합니다".into(),
                    grant_sha256: format!("{:x}", Sha256::digest(b"pinned")),
                    expires_at: expiry.to_rfc3339(),
                },
            })
            .await
            .unwrap();
            let mut both = details(expiry, "pinned", false);
            both["available_count"] = json!(2);
            both["credits"]
                .as_array_mut()
                .unwrap()
                .insert(0, details(later, "future", false)["credits"][0].clone());
            let first = match case {
                "other_id" => details(expiry, "different", false),
                "other_expiry" => details(later, "pinned", false),
                _ => both.clone(),
            };
            queue(&f, [first]);
            q.test_automation_tick(now).await;
            if case == "normal" {
                queue(
                    &f,
                    [
                        both,
                        usage(1, 1),
                        json!({"code":"reset","windows_reset":2}),
                        details(later, "future", false),
                        usage(0, 0),
                    ],
                );
            } else {
                queue(&f, [details(later, "future", false), usage(40, 40)]);
            }
            q.test_automation_tick(
                now + chrono::Duration::seconds(if case == "expired" { 601 } else { 301 }),
            )
            .await;
            q.test_automation_tick(later - chrono::Duration::minutes(10))
                .await;
            let after = q.automation_status().await.unwrap();
            assert!(!after.accounts[0].enabled, "{case}");
            assert_eq!(posts(&f), usize::from(case == "normal"), "{case}");
            if case == "normal" {
                let requests = f.fake.state.requests();
                let sent = requests
                    .iter()
                    .find(|r| r.method == reqwest::Method::POST)
                    .unwrap();
                let body: Value = serde_json::from_slice(&sent.body).unwrap();
                assert_eq!(body["credit_id"], "pinned");
                assert_eq!(after.events[0].kind, Kind::Used);
            }
        }
    }

    #[tokio::test]
    async fn near_full_windows_skip_without_consuming() {
        let f = fixture().await;
        let now = Utc::now();
        schedule(&f, now).await;
        queue(
            &f,
            [
                details(now + chrono::Duration::seconds(600), "pinned", false),
                usage(1, 1),
            ],
        );
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(301))
            .await;
        assert_eq!(posts(&f), 0);
        assert_eq!(
            f.relay.quota.automation_status().await.unwrap().events[0].kind,
            Kind::LowBenefit
        );
    }

    #[tokio::test]
    async fn changed_id_or_expired_credit_is_never_replaced_at_send_time() {
        for expired in [false, true] {
            let f = fixture().await;
            let now = Utc::now();
            schedule(&f, now).await;
            queue(
                &f,
                [details(
                    now + chrono::Duration::seconds(if expired { 300 } else { 600 }),
                    if expired { "pinned" } else { "replacement" },
                    false,
                )],
            );
            f.relay
                .quota
                .test_automation_tick(now + chrono::Duration::seconds(301))
                .await;
            assert_eq!(posts(&f), 0);
            let status = f.relay.quota.automation_status().await.unwrap();
            assert!(matches!(
                status.events[0].kind,
                Kind::Changed | Kind::Unavailable
            ));
        }
    }

    #[tokio::test]
    async fn disable_and_stop_all_cancel_scheduled_credit_before_send() {
        for all in [false, true] {
            let f = fixture().await;
            let now = Utc::now();
            schedule(&f, now).await;
            stop(&f, all).await;
            f.relay
                .quota
                .test_automation_tick(now + chrono::Duration::seconds(301))
                .await;
            assert_eq!(paths(&f).len(), 1);
            assert!(!f.relay.quota.automation_status().await.unwrap().accounts[0].enabled);
        }
    }

    #[tokio::test]
    async fn paused_draining_disabled_and_relogin_accounts_do_not_spend() {
        for mode in 0..4 {
            let f = fixture().await;
            let now = Utc::now();
            schedule(&f, now).await;
            f.relay
                .quota
                .store
                .update_metadata(&f.ids[0], |account| match mode {
                    0 => account.user_state = UserState::Paused,
                    1 => account.drain = true,
                    2 => account.user_state = UserState::Disabled,
                    _ => {
                        account.health = Health::NeedsRelogin {
                            reason: "synthetic".into(),
                            since: now,
                        }
                    }
                })
                .unwrap();
            f.relay
                .quota
                .test_automation_tick(now + chrono::Duration::seconds(301))
                .await;
            assert_eq!(posts(&f), 0);
            assert_eq!(paths(&f).len(), 1);
        }
    }

    #[tokio::test]
    async fn restart_with_unfinished_dispatch_stops_every_account_before_any_fetch() {
        let f = fixture_count(2).await;
        let now = Utc::now();
        enable_id(&f, &f.ids[0]).await;
        enable_id(&f, &f.ids[1]).await;
        let path = f._root.path().join("state/reset-credits/automation.json");
        let mut book: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        book["attempted"] = json!(now);
        book["pending"] = json!({
            "owner": 1, "account": &f.ids[0],
            "expires": now + chrono::Duration::minutes(5)
        });
        std::fs::write(path, serde_json::to_vec(&book).unwrap()).unwrap();

        let next = fresh_poller(&f);
        next.test_automation_tick(now).await;
        let restarted = fresh_poller(&f);
        restarted
            .test_automation_tick(now + chrono::Duration::hours(2))
            .await;
        let status = restarted.automation_status().await.unwrap();
        assert_eq!(status.warning, Some(Kind::UncertainStop));
        assert!(status.accounts.iter().all(|a| !a.enabled));
        assert_eq!(status.events.len(), 1);
        assert!(paths(&f).is_empty());
    }

    #[tokio::test]
    async fn ambiguous_result_stops_and_restart_does_not_retry() {
        let f = fixture().await;
        let now = Utc::now();
        let expiry = now + chrono::Duration::seconds(600);
        schedule(&f, now).await;
        queue(&f, [details(expiry, "pinned", false), usage(50, 50)]);
        f.fake.state.push(ScriptedResponse::json(
            reqwest::StatusCode::BAD_GATEWAY,
            "{}",
        ));
        queue(&f, [details(expiry, "pinned", false)]);
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(301))
            .await;
        assert_eq!(posts(&f), 1);
        let status = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(status.warning, Some(Kind::UncertainStop));
        assert!(!status.accounts[0].enabled);
        let count = paths(&f).len();
        let restarted = fresh_poller(&f);
        restarted
            .test_automation_tick(now + chrono::Duration::seconds(320))
            .await;
        assert_eq!(paths(&f).len(), count);
        assert!(!restarted.automation_status().await.unwrap().accounts[0].enabled);
    }

    #[tokio::test]
    async fn concurrent_due_ticks_send_at_most_once() {
        let f = fixture().await;
        let now = Utc::now();
        let expiry = now + chrono::Duration::seconds(600);
        schedule(&f, now).await;
        queue(
            &f,
            [
                details(expiry, "pinned", false),
                usage(50, 50),
                json!({"code":"reset","windows_reset":2}),
                details(expiry, "pinned", true),
                usage(0, 0),
            ],
        );
        let at = now + chrono::Duration::seconds(301);
        tokio::join!(
            f.relay.quota.test_automation_tick(at),
            f.relay.quota.test_automation_tick(at)
        );
        assert_eq!(posts(&f), 1);
    }

    #[tokio::test]
    async fn same_expiry_second_credit_forces_stop_after_one_use() {
        let f = fixture().await;
        let now = Utc::now();
        let expiry = now + chrono::Duration::seconds(600);
        let mut initial = details(expiry, "a-pinned", false);
        initial["available_count"] = json!(2);
        let second = details(expiry, "z-second", false)["credits"][0].clone();
        initial["credits"].as_array_mut().unwrap().push(second);
        enable(&f).await;
        queue(&f, [initial.clone()]);
        f.relay.quota.test_automation_tick(now).await;
        let mut applied = initial.clone();
        applied["available_count"] = json!(1);
        applied["credits"][0]["status"] = json!("redeemed");
        queue(
            &f,
            [
                initial,
                usage(50, 50),
                json!({"code":"reset","windows_reset":2}),
                applied,
                usage(0, 0),
            ],
        );
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(301))
            .await;
        assert_eq!(posts(&f), 1);
        let status = f.relay.quota.automation_status().await.unwrap();
        assert_eq!(status.warning, Some(Kind::RapidStop));
        assert!(!status.accounts[0].enabled);
        let count = paths(&f).len();
        f.relay
            .quota
            .test_automation_tick(now + chrono::Duration::seconds(302))
            .await;
        assert_eq!(paths(&f).len(), count);
    }

    #[tokio::test]
    async fn authenticated_http_route_rejects_missing_auth_bad_consent_and_stale_revision() {
        let f = fixture().await;
        let mut config = Config::default();
        config.server.data_port = 0;
        config.server.admin_port = 0;
        let mut servers = http::spawn_with_admin(
            &config,
            LocalSecrets {
                client_key: "synthetic-d38-client".into(),
                admin_token: "synthetic-d38-admin".into(),
            },
            admin::runtime_routes(f.relay.clone(), 0),
        )
        .await
        .unwrap();
        let url = format!(
            "http://{}/admin/v1/reset-credits/automation",
            servers.admin_addr
        );
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(&url)
                .json(&json!({"revision":0,"action":{"type":"stop_all"}}))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        let status: Status = client
            .get(&url)
            .bearer_auth("synthetic-d38-admin")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let account = &status.accounts[0];
        let mut request = Change {
            revision: status.revision,
            action: Action::Enable {
                account: account.id.clone(),
                binding: account.binding.clone(),
                consent: "yes".into(),
            },
        };
        assert!(
            client
                .post(&url)
                .bearer_auth("synthetic-d38-admin")
                .json(&request)
                .send()
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
        if let Action::Enable { consent, .. } = &mut request.action {
            *consent = "I agree".into();
        }
        let enabled: Status = client
            .post(&url)
            .bearer_auth("synthetic-d38-admin")
            .json(&request)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(enabled.accounts[0].enabled);
        assert_eq!(
            client
                .post(&url)
                .bearer_auth("synthetic-d38-admin")
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::CONFLICT
        );
        assert!(paths(&f).is_empty());
        servers.shutdown();
        (&mut servers.data_task).await.unwrap().unwrap();
        (&mut servers.admin_task).await.unwrap().unwrap();
    }
}
