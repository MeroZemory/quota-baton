//! Optional Windows smoke test of the embedded page, listener, core and encrypted vault.
//! Build quota-baton first, then run cargo test -p qb-tray --test settings_browser -- --ignored.
#![cfg(windows)]
use qb_tray::client::{AdminClient, settings_server};
use std::{
    io::Write,
    net::TcpListener,
    process::{Command, Stdio},
    time::Duration,
};

#[test]
#[ignore = "Requires Edge, Python Playwright and a sibling quota-baton binary"]
fn browser_to_live_core() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    qb_core::create_private_directory_new(&home).unwrap();
    let data = TcpListener::bind("127.0.0.1:0").unwrap();
    let admin = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = format!(
        "[server]\ndata_port={}\nadmin_port={}\n[ui]\nlanguage='ko'\n",
        data.local_addr().unwrap().port(),
        admin.local_addr().unwrap().port()
    );
    std::fs::write(home.join("config.toml"), config).unwrap();
    let executable = std::env::current_exe().unwrap();
    let core = executable
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("quota-baton.exe");
    drop((data, admin));
    let mut daemon = Command::new(core)
        .arg("serve")
        .env("QB_HOME", &home)
        .current_dir(&home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let result = Command::new(&executable)
        .args(["--exact", "serve_fixture", "--ignored", "--nocapture"])
        .env("QB_HOME", &home)
        .env("QB_SYNTHETIC_BROWSER_PID", daemon.id().to_string())
        .status();
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert!(result.unwrap().success());
}

#[test]
#[ignore = "Subprocess only"]
fn serve_fixture() {
    let Ok(pid) = std::env::var("QB_SYNTHETIC_BROWSER_PID") else {
        return;
    };
    let home = qb_core::home().unwrap();
    assert_eq!(
        home,
        std::path::PathBuf::from(std::env::var_os("QB_HOME").unwrap())
    );
    assert!(!home.join("api-keys").exists());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let client = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(client) = AdminClient::from_home()
                    && client.health().await.is_ok()
                {
                    break client;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(settings_server::serve(
            client,
            |_| {},
            || {},
            move |url| {
                let _ = tx.send(url);
            },
        ));
        let url = rx.await.unwrap();
        let result = tokio::task::spawn_blocking(move || {
            let mut browser = Command::new("python")
                .args(["-I", "tests/settings_browser.py"])
                .env("QB_TEST_PID", pid)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            browser
                .stdin
                .take()
                .unwrap()
                .write_all(url.as_bytes())
                .unwrap();
            browser.wait().unwrap()
        })
        .await
        .unwrap();
        task.abort();
        assert!(result.success());
        let keys = qb_core::paid::PaidVault::new(&home).list().unwrap();
        assert_eq!(keys.len(), 1);
        assert!(!keys[0].enabled);
        assert_eq!(keys[0].caps.unwrap().daily, 12_340_000);
    });
}
