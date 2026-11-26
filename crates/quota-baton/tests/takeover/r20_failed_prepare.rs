//! Real failed quota persistence, automatic drain recovery and a fresh owner.

use super::*;

#[tokio::test]
async fn r20_failed_quota_prepare_allows_fresh_successor_retry() {
    let _serial = SERIAL
        .get_or_init(|| TokioMutex::const_new(()))
        .lock()
        .await;
    tokio::time::timeout(HARD, async {
        let upstream = CatalogUpstream::start().await;
        let home = Home::new(&upstream.url).await;
        let account = accounts(&home, 1).remove(0);
        let client = client();
        let mut command = home.command();
        command.arg("serve").env("QB_LOG", "info");
        let owner = Core::from_command(command, home.path.join("failed-prepare-owner.stderr"));
        let token = token(&home).await;
        ready(&client, &home, &token, owner.pid).await;

        // Wait for startup's genuine quota observation to finish persisting.
        // Obstruct only this disposable home's exact destination, before the
        // next event, so a periodic flush cannot clear its dirty state first.
        let quota = home.path.join("state/quota.json");
        until(|| {
            fs::read(&quota)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|value| value["accounts"].get(&account).is_some())
        })
        .await;
        fs::remove_file(&quota).unwrap();
        fs::create_dir(&quota).unwrap();

        let mut response = ScriptedResponse::json(StatusCode::OK, r#"{"fake":true}"#);
        for (name, value) in [
            ("x-codex-primary-used-percent", "37"),
            ("x-codex-primary-window-minutes", "300"),
            ("x-codex-primary-reset-after-seconds", "3600"),
        ] {
            response.headers.insert(name, value.parse().unwrap());
        }
        upstream.state.push(response);
        assert_eq!(
            data_account(&client, &home, "r20-dirty-quota-before-drain").await,
            account
        );
        // This warning requires a real dirty quota write attempt, rather than
        // merely a directory at an otherwise clean persistence destination.
        until(|| {
            owner
                .stderr()
                .contains("Quota state write failed; next batch will retry")
        })
        .await;

        let mut command = home.command();
        command.args(["serve", "--takeover"]).env("QB_LOG", "info");
        let first = Core::from_command(command, home.path.join("failed-prepare-first.stderr"));
        let first_status = first.wait(Duration::from_secs(15)).await;
        assert!(
            !first_status.success(),
            "first successor must fail the obstructed drain"
        );
        assert_eq!(first_status.code(), Some(1));
        let first_stderr = first.stderr();
        // request_takeover's internal 503 diagnostic is deliberately replaced
        // by friendly_error; stderr does not expose the HTTP refusal text.
        assert!(
            first_stderr.contains(
                "실패했습니다: 요청을 처리하지 못했습니다. 데이터 폴더와 설정을 확인해 주세요."
            ),
            "first successor must report the sanitized refusal: {first_stderr}"
        );
        assert!(quota.is_dir());
        assert!(
            owner.status().is_none(),
            "failed drain must keep owner alive"
        );
        lease_busy(&home);
        ready(&client, &home, &token, owner.pid).await;
        let state = client
            .get(home.admin_url("/admin/v1/state"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(state.status(), StatusCode::OK);
        assert_eq!(
            state.json::<serde_json::Value>().await.unwrap()["draining"],
            false
        );
        upstream.state.push(ScriptedResponse::json(
            StatusCode::OK,
            r#"{"recovered":true}"#,
        ));
        assert_eq!(
            data_account(&client, &home, "r20-incumbent-serves-after-refusal").await,
            account
        );
        assert!(!phase(&home, owner.pid, "lease_released"));
        assert!(!phase(&home, first.pid, "lease_acquired"));
        // Confirm the old account writer also reopened, rather than only
        // serving from memory while its durable store remained frozen.
        let changed = client
            .patch(home.admin_url(&format!("/admin/v1/accounts/{account}")))
            .bearer_auth(&token)
            .json(&serde_json::json!({"label": "Recovered fixture"}))
            .send()
            .await
            .unwrap();
        assert_eq!(changed.status(), StatusCode::OK);
        fs::remove_dir(&quota).unwrap();
        until(|| quota.is_file()).await;
        assert!(owner.status().is_none());
        lease_busy(&home);
        let mut command = home.command();
        command.args(["serve", "--takeover"]).env("QB_LOG", "info");
        let second = Core::from_command(command, home.path.join("failed-prepare-second.stderr"));
        assert_ne!(first.pid, second.pid);
        ready(&client, &home, &token, second.pid).await;
        assert!(second.status().is_none());
        assert!(owner.wait(Duration::from_secs(5)).await.success());
        lease_busy(&home);
        // A fresh successor must still take over the recovered incumbent.
        until(|| phase(&home, second.pid, "listening")).await;
        until(|| {
            fs::read(&quota)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|value| value["accounts"].get(&account).is_some())
        })
        .await;
        upstream
            .state
            .push(ScriptedResponse::json(StatusCode::OK, r#"{"fake":true}"#));
        assert_eq!(
            data_account(&client, &home, "r20-after-failed-prepare-retry").await,
            account
        );
    })
    .await
    .expect("failed-preparation takeover retry exceeded hard timeout");
}
#[cfg(all(feature = "testkit", debug_assertions))]
mod incident_faults {
    use super::*;

    fn fault_command(home: &Home, fault: &str) -> Command {
        let mut command = home.command();
        command
            .arg("serve")
            .env("QB_TEST_TAKEOVER_HOME", &home.path)
            .env(
                "QB_TEST_TAKEOVER_PROFILE",
                format!("{}/profile", home.usage.url),
            )
            .env("QB_TEST_TAKEOVER_FAULT", fault);
        if matches!(fault, "abandon" | "expire") {
            command.arg("--takeover");
        }
        command
    }

    async fn lifecycle_preflight(client: &Client, home: &Home, token: &str) -> serde_json::Value {
        let response = client
            .get(home.admin_url("/admin/v1/lifecycle/preflight"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    async fn post_drain(client: &Client, home: &Home, token: &str, pid: u32) -> StatusCode {
        client
            .post(home.admin_url("/admin/v1/lifecycle/drain"))
            .bearer_auth(token)
            .json(&serde_json::json!({"recipient_pid": pid}))
            .send()
            .await
            .unwrap()
            .status()
    }

    e2e!(
        r20_worker_panic_refuses_check_and_successor_without_draining,
        {
            let upstream = CatalogUpstream::start().await;
            let home = Home::new(&upstream.url).await;
            let account = accounts(&home, 1).remove(0);
            let client = client();
            let owner = Core::from_command(
                fault_command(&home, "worker_panic"),
                home.path.join("worker-panic.stderr"),
            );
            let token = token(&home).await;
            ready(&client, &home, &token, owner.pid).await;
            let diagnostic = home.path.join("state/observability-worker.json");
            until(|| diagnostic.is_file()).await;
            let bytes = fs::read(diagnostic).unwrap();
            assert!(bytes.len() <= 1024);
            assert!(!String::from_utf8_lossy(&bytes).contains("private-worker-panic-canary"));
            let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(saved["state"], "panicked");
            assert_eq!(saved["pid"].as_u64(), Some(owner.pid as u64));
            assert!(saved["panic_line"].as_u64().is_some());

            let preflight = lifecycle_preflight(&client, &home, &token).await;
            assert_eq!(preflight["worker"], saved);
            assert_eq!(preflight["ready"], false);
            let mut status = home.command();
            status
                .arg("status")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let output = tokio::task::spawn_blocking(move || status.output())
                .await
                .unwrap()
                .unwrap();
            assert!(output.status.success());
            assert!(
                String::from_utf8(output.stdout)
                    .unwrap()
                    .lines()
                    .any(|line| line == "관측 작업 스레드: 비정상")
            );
            let check = Core::from_command(
                {
                    let mut command = home.command();
                    command.args(["serve", "--check"]);
                    command
                },
                home.path.join("worker-panic-check.stderr"),
            );
            assert_eq!(check.wait(Duration::from_secs(6)).await.code(), Some(1));
            let successor = Core::spawn(&home, true);
            assert_eq!(successor.wait(Duration::from_secs(8)).await.code(), Some(1));
            assert_eq!(
                post_drain(&client, &home, &token, successor.pid).await,
                StatusCode::SERVICE_UNAVAILABLE
            );
            assert!(!phase(&home, owner.pid, "lease_released"));
            assert!(!phase(&home, successor.pid, "lease_acquired"));
            lease_busy(&home);
            upstream
                .state
                .push(ScriptedResponse::json(StatusCode::OK, r#"{"ok":true}"#));
            assert_eq!(
                data_account(&client, &home, "worker-panic-keep-serving").await,
                account
            );
            assert!(owner.status().is_none());
        }
    );

    async fn abandoned_grant_keeps_incumbent(fault: &str) {
        let upstream = CatalogUpstream::start().await;
        let home = Home::new(&upstream.url).await;
        let account = accounts(&home, 1).remove(0);
        let client = client();
        let (owner, token) = start(&home, &client).await;
        let abandoned = Core::from_command(
            fault_command(&home, fault),
            home.path.join("abandoned-successor.stderr"),
        );
        until(|| {
            abandoned
                .stderr()
                .contains("Synthetic listener grant received")
        })
        .await;
        if fault == "expire" {
            // The grant is valid for 40 s from the real incumbent's export. The
            // child still owns its imported sockets while we test the expired grant.
            tokio::time::sleep(Duration::from_secs(40)).await;
            assert!(abandoned.status().is_none());
        } else {
            assert_eq!(abandoned.wait(Duration::from_secs(6)).await.code(), Some(1));
        }
        assert_eq!(
            post_drain(&client, &home, &token, abandoned.pid).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            lifecycle_preflight(&client, &home, &token).await["ready"],
            true
        );
        lease_busy(&home);
        upstream
            .state
            .push(ScriptedResponse::json(StatusCode::OK, r#"{"ok":true}"#));
        assert_eq!(
            data_account(&client, &home, "abandoned-grant-keep-serving").await,
            account
        );
        assert!(!phase(&home, owner.pid, "lease_released"));
        assert!(!phase(&home, abandoned.pid, "lease_acquired"));
        assert_eq!(abandoned.wait(Duration::from_secs(7)).await.code(), Some(1));

        let successor = Core::spawn(&home, true);
        ready(&client, &home, &token, successor.pid).await;
        assert!(owner.wait(Duration::from_secs(5)).await.success());
        lease_busy(&home);
        upstream
            .state
            .push(ScriptedResponse::json(StatusCode::OK, r#"{"ok":true}"#));
        assert_eq!(
            data_account(&client, &home, "after-abandoned-grant-takeover").await,
            account
        );
    }

    e2e!(r20_abandoned_listener_recipient_leaves_incumbent_usable, {
        abandoned_grant_keeps_incumbent("abandon").await;
    });

    e2e!(r20_expired_listener_recipient_leaves_incumbent_usable, {
        abandoned_grant_keeps_incumbent("expire").await;
    });

    e2e!(
        r20_recipient_dies_after_durable_preparation_before_lease_release,
        {
            let upstream = CatalogUpstream::start().await;
            let home = Home::new(&upstream.url).await;
            let config = home.path.join("config.toml");
            let mut contents = fs::read_to_string(&config).unwrap();
            contents.push_str("\n[routing_replay]\nenabled=true\n");
            fixture_support::write_private(config, contents).unwrap();
            // A normal rotation cannot replace a credential with an earlier
            // last-refresh timestamp. This case must start with an older one.
            let initial_refresh = chrono::Utc::now() - chrono::Duration::days(1);
            let account = accounts_with_last_refresh_at(&home, 1, initial_refresh).remove(0);
            let client = client();
            let owner = Core::from_command(
                fault_command(&home, "pause_before_release"),
                home.path.join("prepared-owner.stderr"),
            );
            let token = token(&home).await;
            ready(&client, &home, &token, owner.pid).await;
            let first_epoch = home.path.join("state/decision-tape-v9/e00/manifest.json");
            let forecast = home.path.join("state/forecast-log/checkpoint.json");
            let field = |path: &Path, name: &str| {
                fs::read(path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| v[name].as_bool())
            };
            until(|| field(&first_epoch, "sealed") == Some(false)).await;
            until(|| field(&forecast, "clean") == Some(false)).await;

            let abandoned = Core::spawn(&home, true);
            until(|| home.path.join("state/test-takeover-prepared").is_file()).await;
            assert_eq!(field(&first_epoch, "sealed"), Some(true));
            assert_eq!(field(&forecast, "clean"), Some(true));
            lease_busy(&home);
            assert!(abandoned.status().is_none());
            abandoned.child.lock().unwrap().kill().unwrap();
            assert!(!abandoned.wait(Duration::from_secs(5)).await.success());
            fs::File::create_new(home.path.join("state/test-takeover-proceed")).unwrap();

            let second_epoch = home.path.join("state/decision-tape-v9/e01/manifest.json");
            until(|| field(&second_epoch, "sealed") == Some(false)).await;
            until(|| field(&forecast, "clean") == Some(false)).await;
            tokio::time::timeout(Duration::from_secs(6), async {
                while lifecycle_preflight(&client, &home, &token).await["ready"] != true {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(owner.status().is_none());
            assert!(!phase(&home, owner.pid, "lease_released"));
            assert!(!phase(&home, abandoned.pid, "lease_acquired"));
            lease_busy(&home);
            let changed = client
                .patch(home.admin_url(&format!("/admin/v1/accounts/{account}")))
                .bearer_auth(&token)
                .json(&serde_json::json!({"label": "Prepared handover cancelled"}))
                .send()
                .await
                .unwrap();
            assert_eq!(changed.status(), StatusCode::OK);
            home.token.state.push(ScriptedResponse::json(
                StatusCode::OK,
                r#"{"access_token":"synthetic-restored-access","refresh_token":"synthetic-restored-refresh","expires_in":3600,"token_type":"Bearer"}"#,
            ));
            let refreshed = client
                .post(home.admin_url(&format!("/admin/v1/accounts/{account}/refresh")))
                .bearer_auth(&token)
                .json(&serde_json::json!({"force": true}))
                .send()
                .await
                .unwrap();
            if refreshed.status() != StatusCode::OK {
                let outcomes = tokio::time::timeout(Duration::from_millis(500), async {
                    loop {
                        let outcomes = ledger(&home)
                            .into_iter()
                            .filter(|row| row["event"] == "token_refresh")
                            .filter_map(|row| row["outcome"].as_str().map(str::to_owned))
                            .collect::<Vec<_>>();
                        if !outcomes.is_empty() {
                            break outcomes;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap_or_default();
                panic!(
                    "native refresh after rollback: status {}, fake token posts {}, recorded outcomes {:?}",
                    refreshed.status(),
                    home.token.state.requests().len(),
                    outcomes
                );
            }
            assert_eq!(
                refreshed.json::<serde_json::Value>().await.unwrap()["outcome"],
                "success"
            );
            assert_eq!(home.token.state.requests().len(), 1);
            assert_eq!(
                home.token.state.requests()[0].path_and_query,
                "/oauth/token"
            );
            let stored = AccountStore::list_metadata(&home.path).unwrap().remove(0);
            assert!(stored.token_meta.last_refresh_at > Some(initial_refresh));
            assert!(!stored.token_meta.refresh_uncertain);

            upstream
                .state
                .push(ScriptedResponse::json(StatusCode::OK, r#"{"ok":true}"#));
            assert_eq!(
                data_account(&client, &home, "after-recipient-dies-before-release").await,
                account
            );

            assert!(upstream.state.requests().iter().any(|request| {
                request.path_and_query == "/responses"
                    && request
                        .headers
                        .get("authorization")
                        .is_some_and(|value| value == "Bearer synthetic-restored-access")
            }));

            let successor = Core::spawn(&home, true);
            ready(&client, &home, &token, successor.pid).await;
            assert!(owner.wait(Duration::from_secs(5)).await.success());
            lease_busy(&home);
            upstream
                .state
                .push(ScriptedResponse::json(StatusCode::OK, r#"{"ok":true}"#));
            assert_eq!(
                data_account(&client, &home, "after-retrying-prepared-handover").await,
                account
            );
        }
    );
}
