use super::*;
use serde_json::{Value, json};

const ID: &str = "cx-123abc";

fn sample(at: DateTime<Utc>, used: f64, reset: DateTime<Utc>) -> Value {
    json!({"source":"poll","observed_at":at,"windows":[
        {"name":"7d","used_pct":used,"observed_at":at,"reset_at":reset}
    ]})
}

fn poll(obs: &Observability, value: Value) -> (Value, Value) {
    obs.observe_codex_poll_reported(ID, value, &BTreeSet::new(), None, 0)
        .unwrap()
}

fn event(used: u32, reset: DateTime<Utc>) -> Value {
    json!({"type":"codex.rate_limits","rate_limits":{"secondary":{
        "used_percent":used,"window_minutes":10080,"reset_at":reset.timestamp()
    }}})
}

fn headers(used: u32, reset: DateTime<Utc>) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("x-codex-secondary-window-minutes", "10080".parse().unwrap());
    h.insert(
        "x-codex-secondary-used-percent",
        used.to_string().parse().unwrap(),
    );
    h.insert(
        "x-codex-secondary-reset-at",
        reset.timestamp().to_string().parse().unwrap(),
    );
    h
}

fn window<'a>(s: &'a Value, name: &str) -> &'a Value {
    s["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["name"] == name)
        .unwrap()
}

#[test]
fn mixed_weekly_reports_publish_only_confirmed_round_and_real_deductions() {
    let dir = tests::directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let old = Utc::now() - Duration::minutes(1);
    let new = old + Duration::days(7);
    poll(&obs, sample(old - Duration::minutes(1), 80., old));
    let delayed = Utc::now();
    for used in [80, 84] {
        let update = obs.observe_codex_event_reported(ID, &event(0, new));
        if used == 80 {
            assert!(update.unwrap().1["windows"].as_array().unwrap().is_empty());
        } else {
            assert!(update.is_none());
        }
        let held = obs.quota_snapshot(ID).unwrap();
        assert_eq!(window(&held, "7d")["used_pct"], 80.);
        assert!(held["pending_resets"]["7d"].is_string());
        let accepted = obs
            .observe_headers_snapshot(ID, Provider::Codex, &headers(used, old))
            .unwrap();
        assert_eq!(window(&accepted, "7d")["used_pct"], f64::from(used));
    }
    let before = obs.quota_snapshot(ID).unwrap();
    assert!(
        obs.observe_codex_poll_reported(ID, sample(delayed, 0., new), &BTreeSet::new(), None, 0)
            .is_none()
    );
    assert_eq!(before, obs.quota_snapshot(ID).unwrap());
    let (confirmed, _) = poll(&obs, sample(Utc::now(), 1., new));
    assert_eq!(window(&confirmed, "7d")["used_pct"], 1.);
    assert!(confirmed["pending_resets"].is_null());
    let mut late = event(100, old);
    late["limit_reached"] = json!(true);
    late["serving_from_credits"] = json!(true);
    assert!(obs.observe_codex_event_reported(ID, &late).is_none());
    assert_eq!(obs.quota_snapshot(ID).unwrap(), confirmed);
    let (same, _) = poll(&obs, sample(Utc::now(), 2., new + Duration::seconds(50)));
    assert_eq!(window(&same, "7d")["reset_at"], json!(new));
    let view = obs.dashboard().usage_page(1).unwrap();
    let series = &view.accounts[0].windows[0];
    assert!(
        !series
            .points
            .iter()
            .any(|(_, p)| *p == Some(0.) || *p == Some(100.))
    );
    assert!(series.points.iter().any(|(_, p)| *p == Some(84.)));
    assert_eq!(series.resets.len(), 1);
}

#[test]
fn pending_survives_restart_rejects_release_and_is_pruned_on_removal() {
    let dir = tests::directory();
    let old = Utc::now() + Duration::hours(1);
    let new = old + Duration::days(7);
    {
        let obs = Observability::new(dir.path(), None).unwrap();
        poll(&obs, sample(Utc::now(), 95., old));
        let mut denial = event(0, new);
        denial["limit_reached"] = json!(true);
        denial["serving_from_credits"] = json!(true);
        let (held, _) = obs.observe_codex_event_reported(ID, &denial).unwrap();
        assert_eq!(held["signals"]["limit_reached"], true);
        assert_eq!(held["signals"]["serving_from_credits"], true);
        obs.flush().unwrap();
    }
    let obs = Observability::new(dir.path(), None).unwrap();
    let mut false_recovery = sample(Utc::now(), 0., old);
    false_recovery["signals"] = json!({"limit_reached":false,"serving_from_credits":false});
    let (held, reported) = poll(&obs, false_recovery);
    assert!(held["pending_resets"]["7d"].is_string());
    assert_eq!(window(&held, "7d")["used_pct"], 95.);
    assert!(window(&held, "7d")["observed_at"].is_null());
    assert!(reported["windows"].as_array().unwrap().is_empty());
    assert_eq!(held["signals"]["limit_reached"], true);
    assert_eq!(held["signals"]["serving_from_credits"], true);
    obs.reconcile_accounts(&[]).unwrap();
    assert!(obs.quota_snapshot(ID).is_none());
    let (registered, _) = poll(&obs, sample(Utc::now(), 5., old));
    assert_eq!(window(&registered, "7d")["used_pct"], 5.);
    assert!(registered["pending_resets"].is_null());
}

#[test]
fn redemption_needs_ack_and_fresh_measurement_even_when_deadline_does_not_change() {
    let dir = tests::directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let reset = Utc::now() + Duration::days(3);
    poll(&obs, sample(Utc::now(), 88., reset));
    let stale = Utc::now();
    let (held, _) = poll(&obs, sample(Utc::now(), 17., reset));
    assert_eq!(window(&held, "7d")["used_pct"], 88.);
    assert!(held["pending_resets"]["7d"].is_string());
    assert!(
        obs.observe_codex_poll_reported(ID, sample(stale, 17., reset), &BTreeSet::new(), None, 1)
            .is_none()
    );
    let (confirmed, _) = obs
        .observe_codex_poll_reported(
            ID,
            sample(Utc::now(), 17., reset),
            &BTreeSet::new(),
            None,
            1,
        )
        .unwrap();
    assert!(confirmed["pending_resets"].is_null());
    assert_eq!(window(&confirmed, "7d")["used_pct"], 17.);
    assert!(
        obs.observe_codex_poll_reported(ID, sample(stale, 88., reset), &BTreeSet::new(), None, 0)
            .is_none()
    );
    let charge = obs
        .observe_headers_snapshot(ID, Provider::Codex, &headers(18, reset))
        .unwrap();
    assert_eq!(window(&charge, "7d")["used_pct"], 18.);
    obs.flush().unwrap();
    drop(obs);
    let obs = Observability::new(dir.path(), None).unwrap();
    let mut late = event(88, reset);
    late["limit_reached"] = json!(true);
    late["serving_from_credits"] = json!(true);
    let (pending, reported) = obs.observe_codex_event_reported(ID, &late).unwrap();
    assert_eq!(window(&pending, "7d")["used_pct"], 18.);
    assert!(reported["windows"].as_array().unwrap().is_empty());
    assert_eq!(pending["signals"]["limit_reached"], true);
    assert_eq!(pending["signals"]["serving_from_credits"], true);
    let (checked, _) = poll(&obs, sample(Utc::now(), 19., reset));
    assert!(checked["pending_resets"].is_null());
    assert_eq!(window(&checked, "7d")["used_pct"], 19.);
    assert_eq!(checked["signals"]["limit_reached"], true);
    assert_eq!(checked["signals"]["serving_from_credits"], true);
}

#[test]
fn a_single_acknowledged_reset_cannot_confirm_two_ambiguous_drops() {
    let dir = tests::directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let reset = Utc::now() + Duration::hours(2);
    let both = |used| {
        let at = Utc::now();
        let mut v = sample(at, used, reset);
        v["windows"].as_array_mut().unwrap().push(json!({
            "name":"5h","used_pct":used,"reset_at":reset,"observed_at":at
        }));
        v
    };
    poll(&obs, both(88.));
    let (held, reported) = obs
        .observe_codex_poll_reported(ID, both(17.), &BTreeSet::new(), None, 1)
        .unwrap();
    assert_eq!(held["pending_resets"].as_object().unwrap().len(), 2);
    assert!(reported["windows"].as_array().unwrap().is_empty());
}

#[test]
fn short_window_rollover_does_not_release_weekly_limit_or_paid_hold() {
    let dir = tests::directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let at = Utc::now() - Duration::minutes(3);
    let weekly = at + Duration::days(4);
    let mut initial = sample(at, 100., weekly);
    initial["signals"] =
        json!({"active_limit":"7d","limit_reached":true,"serving_from_credits":true});
    initial["windows"].as_array_mut().unwrap().push(json!({
        "name":"5h","used_pct":75.,"reset_at":at + Duration::minutes(1),"observed_at":at
    }));
    poll(&obs, initial);
    let sent = Utc::now();
    let (merged, reported) = poll(
        &obs,
        json!({"source":"poll","observed_at":sent,"windows":[{
            "name":"5h","used_pct":1.,"reset_at":sent + Duration::hours(5),"observed_at":sent
        }]}),
    );
    assert_eq!(window(&merged, "5h")["used_pct"], 1.);
    assert_eq!(window(&merged, "7d")["observed_at"], json!(at));
    assert_eq!(reported["windows"].as_array().unwrap().len(), 1);
    assert_eq!(merged["signals"]["active_limit"], "7d");
    assert_eq!(merged["signals"]["limit_reached"], true);
    assert_eq!(merged["signals"]["serving_from_credits"], true);
}

#[test]
fn only_the_confirmed_window_restarts_its_forecast() {
    let dir = tests::directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let now = Utc::now();
    let old = now + Duration::minutes(2);
    let short = now + Duration::hours(3);
    for (minute, used) in [(15, 10.), (10, 12.), (5, 14.)] {
        let at = now - Duration::minutes(minute);
        let mut value = sample(at, used, old);
        value["windows"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"5h","used_pct":used,"reset_at":short,"observed_at":at}));
        poll(&obs, value);
    }
    assert!(
        obs.observe_headers_snapshot(ID, Provider::Codex, &headers(13, old))
            .is_none()
    );
    let future = old + Duration::days(7);
    let mut mixed = event(0, future);
    mixed["rate_limits"]["primary"] =
        json!({"window_minutes":300, "used_percent":16, "reset_at":short.timestamp()});
    let (merged, reported) = obs.observe_codex_event_reported(ID, &mixed).unwrap();
    assert_eq!(reported["windows"].as_array().unwrap().len(), 1);
    assert_eq!(window(&reported, "5h")["used_pct"], 16.);
    assert_eq!(window(&merged, "7d")["used_pct"], 14.);
    let sent = Utc::now();
    let before = obs.dashboard().usage_forecast(ID, sent, None);
    assert!(
        before
            .windows
            .iter()
            .find(|w| w.name == "7d")
            .unwrap()
            .recent_pct_per_hour
            .is_some_and(|rate| rate > 0.)
    );
    poll(&obs, sample(sent, 1., future));
    let after = obs.dashboard().usage_forecast(ID, sent, None);
    assert_eq!(
        after.windows.iter().find(|w| w.name == "5h").unwrap(),
        before.windows.iter().find(|w| w.name == "5h").unwrap()
    );
    assert_eq!(
        after
            .windows
            .iter()
            .find(|w| w.name == "7d")
            .unwrap()
            .recent_pct_per_hour,
        None
    );
}

#[test]
fn short_deadline_jitter_never_shortens_a_fresh_hold() {
    for seconds in [1, 120, 300, 301] {
        let dir = tests::directory();
        let obs = Observability::new(dir.path(), None).unwrap();
        let old = DateTime::from_timestamp(Utc::now().timestamp() + 10, 0).unwrap();
        let later = old + Duration::seconds(seconds);
        poll(&obs, sample(Utc::now() - Duration::seconds(1), 100., old));
        let accepted = obs
            .observe_headers_snapshot(ID, Provider::Codex, &headers(100, later))
            .unwrap();
        assert_eq!(window(&accepted, "7d")["reset_at"], json!(later));
        assert_eq!(window(&accepted, "7d")["used_pct"], 100.);
        let _ = obs.observe_codex_event_reported(ID, &event(100, old));
        let held = obs.quota_snapshot(ID).unwrap();
        assert_eq!(window(&held, "7d")["reset_at"], json!(later));
    }
}
