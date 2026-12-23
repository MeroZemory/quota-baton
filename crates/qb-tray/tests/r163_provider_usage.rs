//! Actual admin DTO transport -> snapshot projection -> provider totals.
#![cfg(windows)]
use chrono::{DateTime, Duration, FixedOffset, Utc};
use qb_tray::{
    client::{self, snapshot},
    dashboard_model,
    i18n::{self, UiLanguage},
    provider_usage,
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener},
};

const AT: &str = "2026-10-23T03:12:08Z";
fn now() -> DateTime<Utc> {
    AT.parse().unwrap()
}

fn bundle() -> Value {
    let mut accounts = vec![];
    let mut history = vec![];
    for (id, provider, plan, state, drain, used, hours) in [
        ("cx-000001", "codex", "plus", "active", false, 20., 60),
        ("cx-000002", "codex", "pro", "active", false, 40., 96),
        ("cx-000003", "codex", "free", "active", false, 60., 360),
        ("cx-000004", "codex", "plus", "paused", false, 90., 60),
        ("cx-000005", "codex", "plus", "disabled", false, 90., 60),
        ("cx-000006", "codex", "plus", "active", true, 90., 60),
        ("cl-000001", "claude", "pro", "active", false, 30., 36),
    ] {
        let name = if plan == "free" { "43200m" } else { "7d" };
        let reset = now() + Duration::hours(hours);
        let observed = now() - Duration::seconds(60);
        let mut forecasts = qb_core::usage_forecast::Forecasts::default();
        forecasts.observe(id, name, used, Some(reset), observed);
        accounts.push(json!({"id":id,"provider":provider,"email":format!("{id}@example.test"),"plan":plan,"user_state":state,"drain":drain,"health":{"kind":"ready"},"source":"oauth","pool_eligible":state=="active"&&!drain,
            "windows":[{"name":name,"used_pct":used,"reset_at":reset,"observed_at":observed}],
            "usage_forecast":forecasts.view(id,now(),None)}));
        history.push(json!({"id":id,"windows":[{"name":name,"points":[[now()-Duration::minutes(3),used-2.],[observed,used]],"resets":[],"truncated":false}],"credits_spans":[],"truncated":false}));
    }
    json!({"schema_version":1,"capture_started_at":AT,"capture_completed_at":AT,"utc_offset_seconds":32400,"consistency":"independent_reads","session_details":"not_captured",
        "query":{"sessions_range":"all","activity_days":7,"activity_limit":2000,"usage_hours":48},
        "health":{"ok":true,"version":"synthetic-r163","pid":7,"started_at":AT},
        "state":{"version":"synthetic-r163","accounts":accounts,"pools":{"codex":{"eligible":3},"claude":{"eligible":1}}},
        "sessions":{"move_cost":null,"now":AT,"active_window_secs":60,"sessions":[],"truncated":false},"activity":{"events":[],"next_seq":0,"truncated":false},"usage_history":{"accounts":history,"truncated":false}})
}

async fn transport(wire: &Value) -> snapshot::SnapshotBundleV1 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(![10100, 10101].contains(&port));
    listener.set_nonblocking(true).unwrap();
    let value = wire.clone();
    let worker = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(12);
        for _ in 0..5 {
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < end);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("synthetic accept: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut ch = [0];
                assert_eq!(stream.read(&mut ch).unwrap(), 1);
                request.push(ch[0]);
                assert!(request.len() < 16384);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(
                request
                    .to_lowercase()
                    .contains("authorization: bearer synthetic-r163-admin")
            );
            let path = request.split_whitespace().nth(1).unwrap();
            let key = match path.split('?').next().unwrap() {
                "/admin/v1/health" => "health",
                "/admin/v1/state" => "state",
                "/admin/v1/sessions" => "sessions",
                "/admin/v1/activity" => "activity",
                "/admin/v1/usage-history" => "usage_history",
                _ => panic!("unexpected synthetic route"),
            };
            let body = serde_json::to_vec(&value[key]).unwrap();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    let client = client::AdminClient::new(port, "synthetic-r163-admin").unwrap();
    let mut captured = snapshot::capture(&client).await.unwrap();
    worker.join().unwrap();
    // Freeze capture time, not source observation times, for deterministic renders.
    captured.capture_started_at = now();
    captured.capture_completed_at = now();
    captured.utc_offset_seconds = 32400;
    snapshot::decode(&snapshot::encode(&captured).unwrap()).unwrap()
}

#[tokio::test]
async fn r163_real_dto_capture_retains_provider_values() {
    let captured = transport(&bundle()).await;
    for lang in [UiLanguage::Ko, UiLanguage::En] {
        i18n::with_language(lang, || {
            let data = captured.project(now().into()).unwrap();
            let clock = dashboard_model::Clock {
                now: now().with_timezone(&FixedOffset::east_opt(32400).unwrap()),
                day_start: now() - Duration::hours(12),
                day_end: now() + Duration::hours(12),
            };
            let usage = provider_usage::project_snapshot(&data, &clock);
            let codex = &usage[1];
            assert_eq!(
                (
                    codex.cohort,
                    codex.excluded_paused,
                    codex.excluded_disabled,
                    codex.excluded_other
                ),
                (3, 1, 1, 1)
            );
            assert!((codex.current.remaining.value.unwrap() - 1.8).abs() < 1e-9);
            assert_eq!((codex.weekly, codex.free_30_day), (2, 1));
        });
    }
}

// Keep one ordinary account, but make the other active accounts rely only on
// current quota snapshots. No rate or forecast is fabricated for those accounts.
fn r164_measured_bundle(with_normal_history: bool) -> Value {
    let mut wire = bundle();
    wire["state"]["accounts"]
        .as_array_mut()
        .unwrap()
        .retain(|a| {
            matches!(
                a["id"].as_str().unwrap(),
                "cx-000001" | "cx-000002" | "cx-000003" | "cx-000004"
            )
        });
    for account in wire["state"]["accounts"].as_array_mut().unwrap() {
        account.as_object_mut().unwrap().remove("observed_at");
        for window in account["windows"].as_array_mut().unwrap() {
            window.as_object_mut().unwrap().remove("observed_at");
        }
        if account["id"] == "cx-000001" {
            account["windows"][0]["used_pct"] = json!(100.);
        }
        if !with_normal_history || account["id"] != "cx-000003" {
            account.as_object_mut().unwrap().remove("usage_forecast");
        }
    }
    wire["usage_history"]["accounts"]
        .as_array_mut()
        .unwrap()
        .retain(|a| with_normal_history && a["id"] == "cx-000003");
    wire["state"]["pools"] = json!({"codex":{"eligible":3}});
    wire
}

#[tokio::test]
async fn r164_current_snapshots_measure_remaining_without_forecast_or_history() {
    for with_normal_history in [true, false] {
        let captured = transport(&r164_measured_bundle(with_normal_history)).await;
        i18n::with_language(UiLanguage::En, || {
            let data = captured.project(now().into()).unwrap();
            let clock = dashboard_model::Clock {
                now: now().with_timezone(&FixedOffset::east_opt(32400).unwrap()),
                day_start: now() - Duration::hours(12),
                day_end: now() + Duration::hours(12),
            };
            let usage = provider_usage::project_snapshot(&data, &clock);
            let codex = &usage[1];
            assert_eq!((codex.cohort, codex.excluded_paused), (3, 1));
            assert_eq!((codex.excluded_disabled, codex.excluded_other), (0, 0));
            assert_eq!(
                (codex.current.remaining.known, codex.current.remaining.total),
                (3, 3)
            );
            // Exhausted 0 + snapshot-only 0.6 + ordinary 0.4; paused is excluded.
            assert!((codex.current.remaining.value.unwrap() - 1.).abs() < 1e-9);
        });
    }
}

#[tokio::test]
async fn r164_exhausted_snapshot_without_forecast_or_history_is_zero_until_reset() {
    let mut wire = r164_measured_bundle(false);
    wire["state"]["accounts"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a["id"] == "cx-000001");
    wire["state"]["pools"] = json!({"codex":{"eligible":1}});
    let captured = transport(&wire).await;
    let reset = now() + Duration::hours(60);
    for (at, expected) in [
        (now(), Some(0.)),
        (reset - Duration::seconds(1), Some(0.)),
        (reset, Some(1.)),
    ] {
        let data = captured.project(at.into()).unwrap();
        let clock = dashboard_model::Clock {
            now: at.with_timezone(&FixedOffset::east_opt(32400).unwrap()),
            day_start: at - Duration::hours(12),
            day_end: at + Duration::hours(12),
        };
        let usage = provider_usage::project_snapshot(&data, &clock);
        let codex = &usage[1];
        assert_eq!(codex.cohort, 1);
        assert_eq!(codex.current.remaining.value, expected, "at {at}");
        assert_eq!(codex.current.remaining.total, 1);
        assert_eq!(
            codex.current.remaining.known,
            usize::from(expected.is_some())
        );
    }
}

#[tokio::test]
async fn r165_real_dto_exhausted_and_sparse_accounts_span_the_full_history() {
    let mut wire = bundle();
    wire["state"]["accounts"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a["id"] == "cx-000001" || a["id"] == "cx-000002");
    for account in wire["state"]["accounts"].as_array_mut().unwrap() {
        account.as_object_mut().unwrap().remove("usage_forecast");
        if account["id"] == "cx-000001" {
            account["windows"][0]["used_pct"] = json!(100.);
            // A fresh poll's receipt time is not an exhaustion-onset time.
            // With no earlier history/onset, the current window bounds zero.
            account["windows"][0]["observed_at"] = json!(now() - Duration::seconds(60));
        }
    }
    wire["usage_history"]["accounts"] = json!([{
        "id":"cx-000002", "windows":[{"name":"7d", "resets":[], "points":[
            [now()-Duration::hours(20),20.],
            [now()-Duration::hours(12),40.]
        ], "truncated":false}], "credits_spans":[], "truncated":false
    }]);
    wire["state"]["pools"] = json!({"codex":{"eligible":1}});
    let captured = transport(&wire).await;
    for lang in [UiLanguage::Ko, UiLanguage::En] {
        i18n::with_language(lang, || {
            let data = captured.project(now().into()).unwrap();
            let clock = dashboard_model::Clock {
                now: now().with_timezone(&FixedOffset::east_opt(32400).unwrap()),
                day_start: now() - Duration::hours(12),
                day_end: now() + Duration::hours(12),
            };
            let usage = provider_usage::project_snapshot(&data, &clock);
            let p = &usage[1];
            assert_eq!((p.cohort, p.current.remaining.known), (2, 2));
            let mut end = p.from;
            for pair in p.knots.windows(2).filter(|pair| pair[0].at < p.now) {
                assert_eq!(pair[0].at, end, "no hole before known span");
                assert!(pair[0].right.remaining.value.is_some());
                assert!(pair[1].left.remaining.value.is_some());
                end = pair[1].at.min(p.now);
            }
            assert_eq!(end, p.now, "remaining spans now-19h through Now");
            assert_eq!(p.knots.first().unwrap().at, p.from);
            assert!((p.knots.first().unwrap().right.remaining.value.unwrap() - 0.8).abs() < 1e-9);
            assert!((p.current.remaining.value.unwrap() - 0.6).abs() < 1e-9);
        });
    }
}
