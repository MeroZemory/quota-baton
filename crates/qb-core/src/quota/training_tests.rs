// Included in quota::tests to reuse its isolated project-local synthetic store.
mod training_tests {
    use super::*;
    use reqwest::StatusCode as S;

    fn settings(value: serde_json::Value) -> ScriptedResponse {
        ScriptedResponse::json(
            S::OK,
            json!({"grove_enabled": value, "grove_updated_at": "2025-09-07T01:02:03Z",
                "enabled_unrelated": true})
            .to_string(),
        )
    }
    fn status(code: S) -> ScriptedResponse {
        ScriptedResponse::json(code, "{}")
    }
    fn methods(f: &Fixture) -> Vec<String> {
        f.fake
            .state
            .requests()
            .iter()
            .map(|r| {
                assert_eq!(r.path_and_query, "/api/oauth/account/settings");
                r.method.to_string()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_read_reports_exactly_what_the_provider_says() {
        let f = Fixture::with_provider(1, Provider::Claude).await;
        let (p, id) = (&f.relay.quota, &f.ids[0]);
        for (sent, allowed) in [
            (json!(true), Some(true)),
            (json!(false), Some(false)),
            (serde_json::Value::Null, None),
        ] {
            f.fake.state.push(settings(sent));
            let now = p.training(id).await.unwrap();
            assert!(now.applies && now.allowed == allowed && now.changed_at.is_some());
        }
        let request = &f.fake.state.requests()[0];
        assert_eq!(request.headers["authorization"], "Bearer synthetic-usage-access");
        assert_eq!(
            request.headers["user-agent"],
            concat!("quota-baton/", env!("CARGO_PKG_VERSION"))
        );
        // An answer without the field must not read as "not allowed".
        for odd in [
            ScriptedResponse::json(S::OK, "{}"),
            ScriptedResponse::json(S::OK, r#"{"grove_enabled":"false"}"#),
            status(S::INTERNAL_SERVER_ERROR),
        ] {
            f.fake.state.push(odd);
            assert_eq!(p.training(id).await, Err(TrainingError::Unavailable));
        }
        // A refusal says nothing about whether the account can serve.
        let before = f.account(0);
        f.fake.state.push(status(S::FORBIDDEN));
        assert_eq!(p.training(id).await, Err(TrainingError::Refused));
        let after = f.account(0);
        assert_eq!(after.generation, before.generation);
        assert!(matches!(after.health, Health::Ready));
    }

    #[tokio::test]
    async fn a_change_is_only_reported_when_a_fresh_read_shows_it() {
        let f = Fixture::with_provider(1, Provider::Claude).await;
        let (p, id) = (&f.relay.quota, &f.ids[0]);
        let run = |answers: Vec<ScriptedResponse>| async {
            for answer in answers {
                f.fake.state.push(answer);
            }
            p.set_training(id, false).await
        };
        let now = run(vec![settings(json!(false)), settings(json!(false))]).await;
        assert_eq!(now.unwrap().allowed, Some(false));
        assert_eq!(methods(&f), ["PATCH", "GET"]);
        let body: serde_json::Value =
            serde_json::from_slice(&f.fake.state.requests()[0].body).unwrap();
        assert_eq!(body, json!({"grove_enabled": false}));
        // Accepted, yet nothing changed.
        let now = run(vec![settings(json!(false)), settings(json!(true))]).await;
        assert_eq!(now, Err(TrainingError::Refused));
        let now = run(vec![status(S::FORBIDDEN), settings(json!(true))]).await;
        assert_eq!(now, Err(TrainingError::Refused));
        // Nobody can say what the change did.
        let now = run(vec![settings(json!(false)), status(S::BAD_GATEWAY)]).await;
        assert_eq!(now, Err(TrainingError::Unknown));
        assert!(matches!(f.account(0).health, Health::Ready));
    }

    #[tokio::test]
    async fn accounts_without_such_a_choice_are_never_asked_about() {
        let f = Fixture::with_provider(1, Provider::Codex).await;
        let p = &f.relay.quota;
        assert_eq!(p.training(&f.ids[0]).await, Err(TrainingError::Excluded));
        assert_eq!(p.training("cl-ffffff").await, Err(TrainingError::NotFound));
        assert!(f.fake.state.requests().is_empty());

        let f = Fixture::with_provider(1, Provider::Claude).await;
        let (p, id) = (&f.relay.quota, &f.ids[0]);
        p.store
            .update_metadata(id, |a| a.plan = Some("team".into()))
            .unwrap();
        assert!(!p.training(id).await.unwrap().applies);
        assert_eq!(p.set_training(id, true).await, Err(TrainingError::Refused));
        p.store
            .update_metadata(id, |a| {
                a.plan = Some("max_20x".into());
                a.health = Health::NeedsRelogin {
                    reason: "synthetic".into(),
                    since: Utc::now(),
                };
            })
            .unwrap();
        assert_eq!(p.set_training(id, true).await, Err(TrainingError::Excluded));
        assert!(f.fake.state.requests().is_empty());
    }

    #[tokio::test]
    async fn the_admin_route_keeps_the_cases_apart() {
        let f = Fixture::with_provider(1, Provider::Claude).await;
        let mut config = Config::default();
        config.server.data_port = 0;
        config.server.admin_port = 0;
        let mut servers = crate::http::spawn_with_admin(
            &config,
            crate::local_secrets::LocalSecrets {
                client_key: "synthetic-training-client".into(),
                admin_token: "synthetic-training-admin".into(),
            },
            crate::admin::runtime_routes(f.relay.clone(), 0),
        )
        .await
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{}/admin/v1/accounts", servers.admin_addr);
        let url = format!("{base}/{}/training", f.ids[0]);
        let send = |request: reqwest::RequestBuilder| async move {
            let reply = request
                .bearer_auth("synthetic-training-admin")
                .send()
                .await
                .unwrap();
            let code = reply.status().as_u16();
            (code, reply.json::<serde_json::Value>().await.unwrap())
        };
        assert_eq!(client.get(&url).send().await.unwrap().status().as_u16(), 401);
        assert!(f.fake.state.requests().is_empty());

        f.fake.state.push(settings(json!(false)));
        let (code, body) = send(client.get(&url)).await;
        assert_eq!(code, 200);
        assert_eq!(
            body,
            json!({"applies": true, "allowed": false, "changed_at": "2025-09-07T01:02:03Z"})
        );
        for answer in [settings(json!(true)), settings(json!(true))] {
            f.fake.state.push(answer);
        }
        let (code, body) = send(client.post(&url).json(&json!({"allowed": true}))).await;
        assert_eq!((code, &body["allowed"]), (200, &json!(true)));
        assert_eq!(methods(&f), ["GET", "PATCH", "GET"]);
        // Nothing but the one choice can be sent through.
        let odd = json!({"allowed": true, "grove_enabled": false});
        assert_eq!(send(client.post(&url).json(&odd)).await.0, 400);
        assert_eq!(send(client.post(&url).json(&json!({}))).await.0, 400);
        assert_eq!(send(client.get(format!("{base}/cl-ffffff/training"))).await.0, 404);
        assert_eq!(methods(&f).len(), 3);
        for answer in [settings(json!(true)), settings(json!(true))] {
            f.fake.state.push(answer);
        }
        let off = json!({"allowed": false});
        assert_eq!(send(client.post(&url).json(&off)).await.0, 422);
        for answer in [settings(json!(true)), status(S::BAD_GATEWAY)] {
            f.fake.state.push(answer);
        }
        assert_eq!(send(client.post(&url).json(&off)).await.0, 502);
        f.fake.state.push(status(S::BAD_GATEWAY));
        assert_eq!(send(client.get(&url)).await.0, 503);
        servers.shutdown();
        (&mut servers.data_task).await.unwrap().unwrap();
        (&mut servers.admin_task).await.unwrap().unwrap();
    }
}
