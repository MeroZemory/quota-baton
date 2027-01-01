use super::tests::{directory, record};
use super::*;
#[test]
fn quota_takeover_pause_preserves_latest_state_and_cancel_resumes() {
    let dir = directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-codex-limit-reached", "true".parse().unwrap());
    obs.observe_headers("cx-before", Provider::Codex, &headers);
    obs.prepare_quota_takeover().unwrap();
    let path = dir.path().join("state/quota.json");
    let before = fs::read(&path).unwrap();
    obs.prepare_quota_takeover().unwrap();
    obs.observe_headers("cx-during", Provider::Codex, &headers);
    let revision = obs.dashboard.revisions().0;
    obs.dashboard.account_event(
        crate::dashboard::history::ActivityKind::Login,
        Provider::Codex,
        Some("cx-during"),
        None,
        None,
    );
    assert!(obs.dashboard.revisions().0 > revision);
    obs.record_request(record());
    obs.flush().unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    // Preparation leaves ledger writes and the worker running.
    assert!(obs.worker_healthy());
    let ledger = dir
        .path()
        .join("ledger")
        .join(format!("{}.jsonl", Utc::now().format("%Y-%m-%d")));
    assert_eq!(fs::read_to_string(ledger).unwrap().lines().count(), 1);
    obs.cancel_quota_takeover().unwrap();
    obs.cancel_quota_takeover().unwrap();
    obs.flush().unwrap();
    let after: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(after["accounts"]["cx-before"].is_object());
    assert!(after["accounts"]["cx-during"].is_object());
    obs.freeze_quota().unwrap();
    assert!(obs.cancel_quota_takeover().is_err());
    assert!(obs.prepare_quota_takeover().is_err());
}

#[test]
fn quota_takeover_failed_prepare_does_not_pause_writer() {
    let dir = directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    let path = dir.path().join("state/quota.json");
    fs::create_dir(&path).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-codex-limit-reached", "true".parse().unwrap());
    obs.observe_headers("cx-synthetic", Provider::Codex, &headers);
    assert!(obs.prepare_quota_takeover().is_err());
    assert!(obs.worker_healthy());
    fs::remove_dir(&path).unwrap();
    obs.flush().unwrap();
    let quota: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(quota["accounts"]["cx-synthetic"].is_object());
}

#[test]
fn quota_takeover_reports_past_append_failure_once_without_freezing_the_writer() {
    let dir = directory();
    let obs = Observability::new(dir.path(), None).unwrap();
    // 실패한 기록 뒤에 원인이 해소되어도 첫 명시적 저장은 실패를 알려야 한다.
    let path = dir
        .path()
        .join("ledger")
        .join(format!("{}.jsonl", Utc::now().format("%Y-%m-%d")));
    fs::create_dir_all(&path).unwrap();
    obs.record_request(record());
    // 같은 작업자 큐에서 이 사건 뒤에 실행한다. 저장 실패 보고를 건너뛰지 않는다.
    assert!(obs.prepare_quota_takeover().is_err());
    fs::remove_dir(&path).unwrap();
    obs.record_request(record());
    obs.prepare_quota_takeover().unwrap();
    assert_eq!(fs::read_to_string(path).unwrap().lines().count(), 1);
    obs.cancel_quota_takeover().unwrap();
    assert!(obs.worker_healthy());
}
