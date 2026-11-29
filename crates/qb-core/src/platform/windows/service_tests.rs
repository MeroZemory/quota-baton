use super::*;

struct Fixture {
    home: std::path::PathBuf,
    config: Config,
    admin: std::net::TcpListener,
    _data: std::net::TcpListener,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let base = executable
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".sandbox/r20-service-bootstrap");
        std::fs::create_dir_all(&base).unwrap();
        let directory = tempfile::tempdir_in(base).unwrap();
        let home = directory.path().join("home");
        crate::platform::create_private_directory_new(&home).unwrap();
        let admin = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        admin.set_nonblocking(true).unwrap();
        let data = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut config = Config::default();
        config.server.data_port = data.local_addr().unwrap().port();
        config.server.admin_port = admin.local_addr().unwrap().port();
        Self {
            home,
            config,
            admin,
            _data: data,
            _directory: directory,
        }
    }
}

#[tokio::test]
async fn r20_takeover_free_lease_does_not_contact_an_unowned_admin_listener() {
    let fixture = Fixture::new();
    assert!(
        !handle_takeover(&fixture.home, &fixture.config, true, false)
            .await
            .unwrap()
    );
    assert!(matches!(
        fixture.admin.accept(),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert!(!fixture.home.join("admin.token").exists());
    let accounts = fixture.home.join("accounts");
    let _lease = crate::platform::Lease::acquire(&accounts).unwrap();
}

#[tokio::test]
async fn r20_takeover_busy_lease_still_requires_authenticated_listener_export() {
    let fixture = Fixture::new();
    let accounts = crate::platform::prepare_account_directory(&fixture.home).unwrap();
    let _owner = crate::platform::Lease::acquire(&accounts).unwrap();
    let error = handle_takeover(&fixture.home, &fixture.config, true, false)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "listener export authentication unavailable"
    );
    assert!(matches!(
        crate::platform::Lease::acquire(&accounts),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
}

#[tokio::test]
async fn r20_takeover_does_not_fall_back_if_export_disappears_after_preflight() {
    let fixture = Fixture::new();
    let accounts = crate::platform::prepare_account_directory(&fixture.home).unwrap();
    let _owner = crate::platform::Lease::acquire(&accounts).unwrap();
    let _secrets = crate::local_secrets::load_or_create(&fixture.home).unwrap();
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut config = fixture.config.clone();
    config.server.admin_port = listener.local_addr().unwrap().port();
    let app = Router::new()
        .route(
            PREFLIGHT_PATH,
            get(|| async {
                Json(serde_json::json!({"ready": true, "worker": {"state": "running"}}))
            }),
        )
        .route(EXPORT_PATH, post(|| async { StatusCode::NOT_FOUND }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        handle_takeover(&fixture.home, &config, true, false),
    )
    .await;
    server.abort();
    let _ = server.await;
    assert_eq!(
        result.unwrap().unwrap_err().to_string(),
        "listener export refused"
    );
    assert!(matches!(
        crate::platform::Lease::acquire(&accounts),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
}

async fn legacy_case(preflight: Option<bool>, verified: bool) -> String {
    let fixture = Fixture::new();
    let accounts = crate::platform::prepare_account_directory(&fixture.home).unwrap();
    let _owner = crate::platform::Lease::acquire(&accounts).unwrap();
    let _secrets = crate::local_secrets::load_or_create(&fixture.home).unwrap();
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut config = fixture.config.clone();
    config.server.admin_port = listener.local_addr().unwrap().port();
    // None: legacy incumbent without the preflight route (404).
    let mut app = Router::new().route(EXPORT_PATH, post(|| async { StatusCode::NOT_FOUND }));
    if let Some(ready) = preflight {
        app = app.route(
            PREFLIGHT_PATH,
            get(move || async move {
                Json(serde_json::json!({"ready": ready, "worker": {"state": "stopped"}}))
            }),
        );
    }
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        handle_takeover(&fixture.home, &config, true, verified),
    )
    .await;
    server.abort();
    let _ = server.await;
    assert!(matches!(
        crate::platform::Lease::acquire(&accounts),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
    result.unwrap().unwrap_err().to_string()
}

#[tokio::test]
async fn legacy_incumbent_requires_explicit_verification() {
    assert_eq!(
        legacy_case(None, false).await,
        "Incumbent observability is unhealthy or unsupported"
    );
    // With the opt-in the successor proceeds to the native export.
    assert_eq!(legacy_case(None, true).await, "listener export refused");
}

#[tokio::test]
async fn legacy_verification_never_overrides_an_unhealthy_preflight() {
    assert_eq!(
        legacy_case(Some(false), true).await,
        "Incumbent observability is unhealthy or unsupported"
    );
}

fn drain_relay(fixture: &Fixture) -> (Arc<RelayState>, Arc<crate::observability::Observability>) {
    let store = Arc::new(crate::accounts::AccountStore::acquire(&fixture.home).unwrap());
    let obs = Arc::new(crate::observability::Observability::new(&fixture.home, None).unwrap());
    let relay = Arc::new(
        RelayState::new(
            store,
            &fixture.config,
            obs.clone(),
            Arc::new(crate::debug_pin::DebugPins::default()),
        )
        .unwrap(),
    );
    (relay, obs)
}

#[tokio::test]
async fn windows_takeover_failed_quota_prepare_restores_admission() {
    let fixture = Fixture::new();
    let (relay, obs) = drain_relay(&fixture);
    let quota = fixture.home.join("state/quota.json");
    std::fs::create_dir(&quota).unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-codex-limit-reached", "true".parse().unwrap());
    obs.observe_headers(
        "cx-synthetic-drain",
        crate::accounts::Provider::Codex,
        &headers,
    );
    assert!(relay.begin_windows_drain(None, 30, false).await.is_err());
    assert!(!relay.is_draining());
    // The HTTP listener shutdown path can attempt early lease release even
    // after failed prep. The lease remains pinned to the original writer.
    relay.release_lease_after_drain();
    assert!(matches!(
        crate::accounts::AccountStore::acquire(&fixture.home),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
    std::fs::remove_dir(&quota).unwrap();
    assert!(relay.begin_windows_drain(None, 30, false).await.is_ok());
    assert!(quota.is_file());
    relay.release_lease_after_drain();
    let _successor = crate::accounts::AccountStore::acquire(&fixture.home).unwrap();
}

#[tokio::test]
async fn windows_takeover_worker_loss_does_not_start_drain() {
    let fixture = Fixture::new();
    let (relay, obs) = drain_relay(&fixture);
    obs.fail_worker_for_test(true);
    tokio::time::timeout(Duration::from_secs(2), async {
        while obs.worker_healthy() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(relay.begin_windows_drain(None, 30, false).await.is_err());
    assert!(!relay.is_draining());
    assert!(matches!(
        crate::accounts::AccountStore::acquire(&fixture.home),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
}

#[tokio::test]
async fn drain_watcher_accepts_completed_preparation_and_keeps_lease() {
    let fixture = Fixture::new();
    let (relay, _obs) = drain_relay(&fixture);
    relay.begin_windows_drain(None, 30, false).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), wait_for_shutdown(relay.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        crate::accounts::AccountStore::acquire(&fixture.home),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
}

#[tokio::test]
async fn drain_watcher_finishes_after_cancellation_or_concurrent_completion() {
    let fixture = Fixture::new();
    let (relay, _obs) = drain_relay(&fixture);
    let preparing_relay = relay.clone();
    let preparing =
        tokio::spawn(async move { preparing_relay.begin_windows_drain(None, 30, false).await });
    relay.wait_for_drain_start().await;
    preparing.abort();
    match preparing.await {
        Err(error) => assert!(error.is_cancelled()),
        Ok(prepared) => {
            // Native export can finish before this task receives drain_start.
            // That completed preparation must also remain safe to observe.
            prepared.unwrap();
        }
    }
    tokio::time::timeout(Duration::from_secs(5), wait_for_shutdown(relay.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        crate::accounts::AccountStore::acquire(&fixture.home),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
}

#[tokio::test]
async fn drain_watcher_preserves_original_successful_preparation() {
    let fixture = Fixture::new();
    let (relay, _obs) = drain_relay(&fixture);
    let (prepared, watched) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            relay.begin_windows_drain(None, 30, false),
            wait_for_shutdown(relay.clone())
        )
    })
    .await
    .unwrap();
    prepared.unwrap();
    watched.unwrap();
    assert!(matches!(
        crate::accounts::AccountStore::acquire(&fixture.home),
        Err(crate::accounts::StoreError::LeaseBusy)
    ));
}
