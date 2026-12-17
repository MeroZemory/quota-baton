use super::*;

// Only child processes see these paths. In particular, CutoverPaths must never
// discover the developer's session map, other clients or plaintext reports.
fn r3_wire_command(home: &Path) -> Command {
    let profile = r3_profile(home).canonicalize().unwrap();
    let appdata = profile.join("AppData/Roaming");
    let mut cmd = command(home);
    cmd.env("USERPROFILE", &profile)
        .env("HOME", &profile)
        .env("APPDATA", &appdata)
        .env("LOCALAPPDATA", profile.join("AppData/Local"))
        .env("CODEX_HOME", profile.join(".codex"))
        .env("CLAUDE_CONFIG_DIR", profile.join(".claude"));
    cmd
}

const R3_SECRETS: &[&str] = &[
    "synthetic-r3-client-secret",
    "synthetic-r3-direct-secret",
    "synthetic-r3-claude-secret",
    "synthetic-r3-nested-secret",
    "synthetic-r3-provider-secret",
];

// The synthetic profile is a sibling of QB_HOME, never inside it: `wire --apply`
// refuses a QB_HOME that contains or is contained in the profile's Codex homes.
struct R3Home {
    home: tempfile::TempDir,
    _profile: tempfile::TempDir,
}

impl R3Home {
    fn path(&self) -> &Path {
        self.home.path()
    }
}

fn r3_profile(home: &Path) -> std::path::PathBuf {
    let name = home.file_name().unwrap().to_str().unwrap();
    home.with_file_name(format!("{name}-synthetic-profile"))
}

fn r3_wire_fixture(codex: bool) -> R3Home {
    let home = fixture();
    let name = home
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let profile_dir = qb_testkit::fixture::prepare_tempdir(
        tempfile::Builder::new()
            .prefix(&format!("{name}-synthetic-profile"))
            .rand_bytes(0)
            .tempdir_in(home.path().parent().unwrap())
            .unwrap(),
    )
    .unwrap();
    let profile = r3_profile(home.path());
    assert_eq!(profile_dir.path(), profile);
    std::fs::create_dir_all(profile.join(".claude")).unwrap();
    std::fs::create_dir_all(profile.join("AppData/Roaming/herdr")).unwrap();
    std::fs::write(
        profile.join("AppData/Roaming/herdr/session-homes.json"),
        "{}",
    )
    .unwrap();
    std::fs::write(home.path().join("client.key"), R3_SECRETS[0]).unwrap();
    std::fs::write(
        profile.join(".claude/settings.json"),
        format!(
            r#"{{"env":{{"ANTHROPIC_BASE_URL":"https://old.invalid","ANTHROPIC_AUTH_TOKEN":"{}"}},"nested":{{"api_key":"{}"}}}}"#,
            R3_SECRETS[2], R3_SECRETS[3]
        ),
    )
    .unwrap();
    if codex {
        std::fs::create_dir_all(profile.join(".codex")).unwrap();
        std::fs::create_dir_all(profile.join("AppData/Roaming/npm")).unwrap();
        std::fs::write(
            profile.join("AppData/Roaming/npm/codex.cmd"),
            "@echo off\r\nrem synthetic launcher; never executed\r\n",
        )
        .unwrap();
        std::fs::write(
            profile.join(".codex/auth.json"),
            format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{}"}}}}"#,
                R3_SECRETS[1]
            ),
        )
        .unwrap();
        std::fs::write(
            profile.join(".codex/config.toml"),
            format!(
                "model = \"synthetic-model\"\nmodel_catalog_json = \"synthetic-catalog.json\"\n\n[features]\nkeep = true\n\n[model_providers.cliproxyapi]\nname = \"CPA\"\nbase_url = \"http://127.0.0.1:10100/v1\"\nexperimental_bearer_token = \"{}\"\n\n[mcp_servers.synthetic.env]\nAPI_KEY = \"{}\"\n",
                R3_SECRETS[4], R3_SECRETS[3]
            ),
        )
        .unwrap();
    }
    R3Home {
        home,
        _profile: profile_dir,
    }
}

fn r3_tree(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn visit(
        root: &Path,
        dir: &Path,
        tree: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            assert!(
                !metadata.file_type().is_symlink(),
                "unexpected fixture link"
            );
            let value = if metadata.is_dir() {
                visit(root, &path, tree);
                None
            } else {
                Some(std::fs::read(&path).unwrap())
            };
            tree.insert(path.strip_prefix(root).unwrap().to_owned(), value);
        }
    }
    let mut tree = std::collections::BTreeMap::new();
    visit(root, root, &mut tree);
    let profile = r3_profile(root);
    if profile.is_dir() {
        let mut nested = std::collections::BTreeMap::new();
        visit(&profile, &profile, &mut nested);
        tree.insert("synthetic-profile".into(), None);
        tree.extend(
            nested
                .into_iter()
                .map(|(path, value)| (Path::new("synthetic-profile").join(path), value)),
        );
    }
    tree
}

fn r3_output(output: &Output) -> String {
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    for secret in R3_SECRETS {
        assert!(!stdout.contains(secret), "A5: secret in stdout");
        assert!(!stderr.contains(secret), "A5: secret in stderr");
    }
    format!("{stdout}\n{stderr}")
}

#[test]
fn r3_wire_help_and_invalid_codex_mode() {
    let home = r3_wire_fixture(false);
    let before = r3_tree(home.path());
    let help = r3_wire_command(home.path())
        .args(["wire", "--help"])
        .bounded_output()
        .unwrap();
    let text = r3_output(&help);
    assert!(help.status.success(), "{text}");
    for expected in [
        "--codex-mode",
        "--claude-mode",
        "--force",
        "default",
        "dedicated",
        "none",
    ] {
        assert!(text.contains(expected), "missing help: {expected}");
    }
    for args in [
        vec!["wire", "--codex-mode", "invalid"],
        vec!["wire", "--codex-mode"],
    ] {
        let output = r3_wire_command(home.path())
            .args(args)
            .bounded_output()
            .unwrap();
        let text = r3_output(&output);
        assert!(!output.status.success(), "{text}");
        assert_eq!(output.status.code(), Some(2), "{text}");
        assert!(text.contains("--codex-mode"), "{text}");
    }
    assert_eq!(r3_tree(home.path()), before);
}

#[test]
fn r3_wire_none_dry_run_without_codex_inputs_or_accounts() {
    let home = r3_wire_fixture(false);
    let before = r3_tree(home.path());
    let output = r3_wire_command(home.path())
        .env_remove("APPDATA")
        .args(["wire", "--claude-mode", "default", "--codex-mode", "none"])
        .bounded_output()
        .unwrap();
    let text = r3_output(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("미리보기:"), "{text}");
    assert!(text.contains("ANTHROPIC_BASE_URL"), "{text}");
    assert!(text.contains("<client key>"), "{text}");
    assert_eq!(r3_tree(home.path()), before);
}

#[test]
fn r3_wire_dedicated_and_auto_dry_runs_leave_source_and_launcher_untouched() {
    for args in [
        vec!["wire", "--claude-mode", "default"],
        vec![
            "wire",
            "--claude-mode",
            "default",
            "--codex-mode",
            "dedicated",
        ],
    ] {
        let home = r3_wire_fixture(true);
        let before = r3_tree(home.path());
        let output = r3_wire_command(home.path())
            .args(args)
            .bounded_output()
            .unwrap();
        let text = r3_output(&output);
        assert!(output.status.success(), "{text}");
        for expected in [
            "미리보기:",
            "codex-qb.cmd",
            ".codex-acct",
            "config.toml",
            "auth.json",
            "<client key>",
            "log_dir",
            "openai_base_url",
            "terminal_title",
            "`codex-qb`로 시작한 세션만 quota-baton을 거칩니다. 기존 `codex`·`codex-ib`·`codex-mz`·`codex-cpa`는 바뀌지 않습니다.",
            "herdr 창에서 `codex-qb` 세션을 재시작 후 이어 열려면 그 세션 ID를 `session-homes.json`에 `~/.codex-acct/qb`로 등록해야 합니다.",
        ] {
            assert!(
                text.contains(expected),
                "missing plan detail {expected}: {text}"
            );
        }
        assert_eq!(r3_tree(home.path()), before);
    }
}

#[test]
fn r3_wire_explicit_default_preserves_legacy_preview() {
    let home = r3_wire_fixture(true);
    let codex = r3_profile(home.path()).join(".codex");
    // Old preview fixtures need not describe the new automatic CPA detection.
    std::fs::write(
        codex.join("config.toml"),
        "openai_base_url = 'https://old.invalid/v1'\n",
    )
    .unwrap();
    std::fs::write(
        codex.join("auth.json"),
        format!(
            r#"{{"auth_mode":"apikey","OPENAI_API_KEY":"{}"}}"#,
            R3_SECRETS[1]
        ),
    )
    .unwrap();
    let before = r3_tree(home.path());
    let output = r3_wire_command(home.path())
        .args([
            "wire",
            "--claude-mode",
            "default",
            "--codex-mode",
            "default",
        ])
        .bounded_output()
        .unwrap();
    let text = r3_output(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("codex.openai_base_url"), "{text}");
    assert!(text.contains("<client key>"), "{text}");
    assert!(!text.contains("codex-qb.cmd"), "{text}");
    assert_eq!(r3_tree(home.path()), before);
}

// APPLY acceptance uses valid local secrets and only canonical synthetic client
// roots. No parent-process environment discovery or mutation is needed.
#[cfg(debug_assertions)]
fn r3_apply_command(home: &Path) -> Command {
    let profile = r3_profile(home).canonicalize().unwrap();
    let mut cmd = r3_wire_command(home);
    cmd.env("USERPROFILE", &profile)
        .env("HOME", &profile)
        .env("APPDATA", profile.join("AppData/Roaming"))
        .env("LOCALAPPDATA", profile.join("AppData/Local"))
        .env("CODEX_HOME", profile.join(".codex"))
        .env("CLAUDE_CONFIG_DIR", profile.join(".claude"));
    cmd
}

#[cfg(debug_assertions)]
fn r3_apply_fixture(upstream: &str) -> R3Home {
    // Seed Codex source files too: None must leave them byte-exact even though
    // the only imported/eligible account below is Claude.
    let home = r3_wire_fixture(true);
    std::fs::remove_file(home.path().join("client.key")).unwrap();
    let secrets = qb_core::local_secrets::load_or_create(home.path()).unwrap();
    assert_eq!(secrets.client_key.len(), 43);
    let mut config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    config.push_str(&format!(
        "[upstream]\ncodex_base={upstream:?}\nanthropic_base={upstream:?}\ncodex_usage_base={upstream:?}\nclaude_usage_base={upstream:?}\ncodex_token_endpoint={upstream:?}\nclaude_token_endpoint={upstream:?}\n"
    ));
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let config = qb_core::config::Config::load(home.path()).unwrap();
    config.upstream.validate().unwrap();
    config.routing.validate().unwrap();
    // The copied preview source contains a legacy CPA URL. Replace it in this
    // fixture too, so every configured endpoint is synthetic numeric loopback.
    let source = r3_profile(home.path()).join(".codex/config.toml");
    let text = std::fs::read_to_string(&source).unwrap();
    std::fs::write(source, text.replace("http://127.0.0.1:10100/v1", upstream)).unwrap();
    let cpa = home.path().join("synthetic-r3-cpa");
    std::fs::create_dir_all(&cpa).unwrap();
    std::fs::write(
        cpa.join("claude.json"),
        serde_json::to_vec(&serde_json::json!({
            "type": "claude", "email": "r3-claude@example.invalid",
            "account_uuid": "synthetic-r3-account",
            "organization_uuid": "synthetic-r3-organization",
            "access_token": R3_SECRETS[2], "refresh_token": R3_SECRETS[3],
            "expired": "2099-01-01T00:00:00Z",
            "last_refresh": "2026-01-01T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();
    {
        let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
        qb_core::accounts::import::run(
            &store,
            &cpa,
            &["claude:r3-claude@example.invalid".to_owned()],
            false,
        )
        .unwrap();
    }
    let accounts = qb_core::accounts::AccountStore::list_metadata(home.path()).unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].provider, qb_core::accounts::Provider::Claude);
    assert!(accounts[0].eligible(None));
    assert!(!home.path().join("journal").exists());
    home
}

#[cfg(debug_assertions)]
async fn r3_apply_core_state(home: &Path, codex_eligible: u64) {
    let config = qb_core::config::Config::load(home).unwrap();
    let secrets = qb_core::local_secrets::load_existing(home).unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .get(format!(
            "http://127.0.0.1:{}/admin/v1/state",
            config.server.admin_port
        ))
        .bearer_auth(&secrets.admin_token)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let state: serde_json::Value = response.json().await.unwrap();
    assert_eq!(state["pools"]["claude"]["eligible"], 1);
    assert_eq!(state["pools"]["codex"]["eligible"], codex_eligible);
    tokio::net::TcpStream::connect(("127.0.0.1", config.server.data_port))
        .await
        .unwrap();
}

#[cfg(debug_assertions)]
fn r3_apply_profile(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut snapshot = std::collections::BTreeMap::new();
    // List only fixture-owned directories and read only known source files.
    // In particular, never walk a new .codex-acct shared-directory junction.
    for dir in [
        "",
        ".claude",
        ".codex",
        "AppData",
        "AppData/Roaming",
        "AppData/Roaming/herdr",
        "AppData/Roaming/npm",
    ] {
        let path = root.join(dir);
        if dir == "AppData/Roaming/npm" && !path.exists() {
            snapshot.insert(Path::new(dir).join("<entries>"), None);
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert!(
            !metadata.file_type().is_symlink(),
            "unexpected fixture link"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(
                metadata.file_attributes() & 0x400,
                0,
                "fixture reparse point"
            );
        }
        let mut names: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        snapshot.insert(
            Path::new(dir).join("<entries>"),
            Some(serde_json::to_vec(&names).unwrap()),
        );
    }
    for file in [
        ".claude/settings.json",
        ".codex/auth.json",
        ".codex/config.toml",
        "AppData/Roaming/herdr/session-homes.json",
        "AppData/Roaming/npm/codex.cmd",
    ] {
        let path = root.join(file);
        let bytes = if file == "AppData/Roaming/npm/codex.cmd" && !path.exists() {
            None
        } else {
            Some(std::fs::read(path).unwrap())
        };
        snapshot.insert(file.into(), bytes);
    }
    snapshot
}

#[cfg(debug_assertions)]
fn r3_apply_output(home: &Path, output: &Output) -> String {
    let text = r3_output(output);
    for secret in ["fake-access-", "fake-refresh-", "fake-id-"] {
        assert!(!text.contains(secret), "synthetic CPA token in CLI output");
    }
    let secrets = qb_core::local_secrets::load_existing(home).unwrap();
    for secret in [&secrets.client_key, &secrets.admin_token] {
        assert!(
            !text.contains(secret.as_str()),
            "generated secret in CLI output"
        );
    }
    text
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_wire_none_apply_with_real_claude_only_core_and_exact_unwire() {
    let _serial = SERVE_SERIAL.lock().await;
    let real_run_before = status_platform::real_run_snapshot().unwrap();
    let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
    let home = r3_apply_fixture(&fake.url);
    let profile = r3_profile(home.path()).canonicalize().unwrap();
    // No npm installation or APPDATA variable may be required for None.
    std::fs::remove_file(profile.join("AppData/Roaming/npm/codex.cmd")).unwrap();
    std::fs::remove_dir(profile.join("AppData/Roaming/npm")).unwrap();
    let before = r3_apply_profile(&profile);
    let core = r2a_core_in(home.path(), &profile).await;
    r3_apply_core_state(home.path(), 0).await;
    let output = r3_apply_command(home.path())
        .env_remove("APPDATA")
        .args([
            "wire",
            "--claude-mode",
            "default",
            "--apply",
            "--codex-mode",
            "none",
        ])
        .bounded_output()
        .unwrap();
    let text = r3_apply_output(home.path(), &output);
    assert!(output.status.success(), "{text}");
    assert!(
        home.path()
            .join(status_platform::TEST_REGISTRY_FILE)
            .is_file(),
        "wire must use the fixture registry, not HKCU"
    );
    status_platform::verify_real_run_unchanged(&real_run_before).unwrap();
    assert!(core.try_wait().unwrap().is_none());
    assert!(home.path().join("journal/wiring.json").is_file());
    let settings_path = profile.join(".claude/settings.json");
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    let secrets = qb_core::local_secrets::load_existing(home.path()).unwrap();
    assert!(settings["env"]["ANTHROPIC_AUTH_TOKEN"].as_str() == Some(secrets.client_key.as_str()));
    let config = qb_core::config::Config::load(home.path()).unwrap();
    assert_eq!(
        settings["env"]["ANTHROPIC_BASE_URL"],
        format!("http://127.0.0.1:{}", config.server.data_port)
    );
    assert!(settings["nested"]["api_key"].as_str() == Some(R3_SECRETS[3]));
    // None creates no new profile, launcher, session map entry or Codex write.
    let after = r3_apply_profile(&profile);
    let mut expected = before.clone();
    expected.insert(
        ".claude/settings.json".into(),
        Some(std::fs::read(settings_path).unwrap()),
    );
    assert!(
        after == expected,
        "None changed files beyond Claude settings"
    );
    let output = r3_apply_command(home.path())
        .env_remove("APPDATA")
        .args(["unwire", "--apply"])
        .bounded_output()
        .unwrap();
    let text = r3_apply_output(home.path(), &output);
    assert!(output.status.success(), "{text}");
    assert!(
        r3_apply_profile(&profile) == before,
        "unwire did not restore exact source bytes"
    );
    assert!(!home.path().join("journal/wiring.json").exists());
    assert!(
        !home
            .path()
            .join(status_platform::TEST_REGISTRY_FILE)
            .exists(),
        "unwire must remove the now-empty fixture registry"
    );
    status_platform::verify_real_run_unchanged(&real_run_before).unwrap();
    assert!(core.try_wait().unwrap().is_none());
    drop(core);
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_wire_dedicated_refuses_real_healthy_claude_only_core_without_mutation() {
    let _serial = SERVE_SERIAL.lock().await;
    let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
    let home = r3_apply_fixture(&fake.url);
    let core = r2a_core(home.path()).await;
    r3_apply_core_state(home.path(), 0).await;
    let profile = r3_profile(home.path());
    let before = r3_apply_profile(&profile);
    let config_before = std::fs::read(home.path().join("config.toml")).unwrap();
    let output = r3_apply_command(home.path())
        .args([
            "wire",
            "--claude-mode",
            "default",
            "--apply",
            "--codex-mode",
            "dedicated",
        ])
        .bounded_output()
        .unwrap();
    let text = r3_apply_output(home.path(), &output);
    assert!(!output.status.success());
    // These are the CLI's provider prerequisite diagnostics, not a path or
    // connection failure: startup has authenticated the real core's health.
    assert!(text.contains("활성 계정"), "{text}");
    assert!(core.try_wait().unwrap().is_none());
    assert!(
        r3_apply_profile(&profile) == before,
        "refusal mutated client files"
    );
    assert!(!home.path().join("journal").exists());
    assert!(std::fs::read(home.path().join("config.toml")).unwrap() == config_before);
    assert!(!profile.join(".codex-acct").exists());
    assert!(!profile.join("AppData/Roaming/npm/codex-qb.cmd").exists());
    drop(core);
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_wire_dedicated_apply_with_both_providers_and_unwire_preserves_sessions() {
    let _serial = SERVE_SERIAL.lock().await;
    for claude_mode in ["default", "dedicated"] {
        let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
        let home = r3_apply_fixture(&fake.url);
        let cpa = home.path().join("synthetic-r3-cpa");
        let mut codex = cpa_fixture(1);
        codex["expired"] = serde_json::json!("2099-01-01T00:00:00Z");
        std::fs::write(cpa.join("codex.json"), serde_json::to_vec(&codex).unwrap()).unwrap();
        {
            let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
            qb_core::accounts::import::run(
                &store,
                &cpa,
                &["codex:synthetic@example.invalid".to_owned()],
                false,
            )
            .unwrap();
        }
        let accounts = qb_core::accounts::AccountStore::list_metadata(home.path()).unwrap();
        assert_eq!(accounts.len(), 2);
        for provider in [
            qb_core::accounts::Provider::Claude,
            qb_core::accounts::Provider::Codex,
        ] {
            assert!(
                accounts
                    .iter()
                    .any(|a| a.provider == provider && a.eligible(None))
            );
        }
        if claude_mode == "dedicated" {
            r3_claude_launcher_fixture(home.path());
        }
        let profile = r3_profile(home.path()).canonicalize().unwrap();
        let direct_sessions = profile.join(".codex/sessions");
        std::fs::create_dir(&direct_sessions).unwrap();
        let direct_session = direct_sessions.join("synthetic-direct.jsonl");
        let direct_bytes = b"{\"session\":\"synthetic-direct\"}\r\n";
        std::fs::write(&direct_session, direct_bytes).unwrap();
        let before = r3_apply_profile(&profile);
        let core = r2a_core_in(home.path(), &profile).await;
        r3_apply_core_state(home.path(), 1).await;
        let output = r3_apply_command(home.path())
            .env("PATH", profile.join("AppData/Roaming/npm"))
            .args([
                "wire",
                "--claude-mode",
                claude_mode,
                "--apply",
                "--codex-mode",
                "dedicated",
            ])
            .bounded_output()
            .unwrap();
        let text = r3_apply_output(home.path(), &output);
        assert!(output.status.success(), "{text}");
        assert!(home.path().join("journal/wiring.json").is_file());
        let qb = profile.join(".codex-acct/qb");
        let auth: serde_json::Value =
            serde_json::from_slice(&std::fs::read(qb.join("auth.json")).unwrap()).unwrap();
        let secrets = qb_core::local_secrets::load_existing(home.path()).unwrap();
        assert!(auth["auth_mode"] == "apikey");
        assert!(auth["OPENAI_API_KEY"].as_str() == Some(secrets.client_key.as_str()));
        assert!(auth.get("tokens").is_none());
        let claude: serde_json::Value = serde_json::from_slice(
            &std::fs::read(profile.join(if claude_mode == "dedicated" {
                ".claude-qb/settings.json"
            } else {
                ".claude/settings.json"
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(
            claude["env"]["ANTHROPIC_AUTH_TOKEN"].as_str() == Some(secrets.client_key.as_str())
        );
        if claude_mode == "dedicated" {
            assert!(
                std::fs::read(profile.join(".claude/settings.json"))
                    .unwrap()
                    .as_slice()
                    == before
                        .get(Path::new(".claude/settings.json"))
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .as_slice()
            );
            assert!(profile.join("AppData/Roaming/npm/claude-qb.cmd").is_file());
        }
        let config = std::fs::read_to_string(qb.join("config.toml"))
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        let core_config = qb_core::config::Config::load(home.path()).unwrap();
        assert_eq!(
            config["openai_base_url"].as_str(),
            Some(format!("http://127.0.0.1:{}/v1", core_config.server.data_port).as_str())
        );
        assert_eq!(
            config["log_dir"].as_str(),
            Some(qb.join("log").to_string_lossy().as_ref())
        );
        assert_eq!(config["model"].as_str(), Some("synthetic-model"));
        assert_eq!(config["features"]["keep"].as_bool(), Some(true));
        assert!(config.get("model_catalog_json").is_none());
        assert_eq!(config["tui"]["terminal_title"].as_array().unwrap().len(), 0);
        let launcher = profile.join("AppData/Roaming/npm/codex-qb.cmd");
        let launcher_text = std::fs::read_to_string(&launcher).unwrap();
        assert!(launcher_text.starts_with("@echo off\r\nsetlocal DisableDelayedExpansion\r\n"));
        assert!(launcher_text.contains("set \"CODEX_HOME=%USERPROFILE%\\.codex-acct\\qb\"\r\n"));
        assert!(launcher_text.contains(
            "launch-client --client codex --command \"%APPDATA%\\npm\\codex.cmd\" -- %*\r\n"
        ));
        assert!(!launcher_text.contains("--settings"));
        assert!(!launcher_text.contains("/s /c"));
        assert!(
            launcher_text.ends_with("chcp %QB_CODEPAGE% >nul\r\nendlocal & exit /b %QB_EXIT%\r\n")
        );
        let wired = r3_apply_profile(&profile);
        for (path, bytes) in &before {
            if path.starts_with(".codex")
                || path.starts_with("AppData/Roaming/herdr")
                || path == Path::new("AppData/Roaming/npm/codex.cmd")
            {
                assert!(
                    wired.get(path) == Some(bytes),
                    "Dedicated changed direct source files"
                );
            }
        }
        assert!(std::fs::read(&direct_session).unwrap() == direct_bytes);
        // Only direct, known paths are touched: never enumerate shared junctions.
        let sessions = qb.join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let session = sessions.join("synthetic-qb.jsonl");
        let session_bytes = b"{\"session\":\"synthetic-qb\"}\r\n";
        std::fs::write(&session, session_bytes).unwrap();
        let output = r3_apply_command(home.path())
            .args(["unwire", "--apply"])
            .bounded_output()
            .unwrap();
        let text = r3_apply_output(home.path(), &output);
        assert!(output.status.success(), "{text}");
        assert!(std::fs::read(session).unwrap() == session_bytes);
        assert!(std::fs::read(direct_session).unwrap() == direct_bytes);
        assert!(!qb.join("auth.json").exists());
        assert!(!qb.join("config.toml").exists());
        assert!(!launcher.exists());
        let journal: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.path().join("journal/wiring.json")).unwrap(),
        )
        .unwrap();
        assert!(journal["retained"] == true);
        // Retained QB sessions keep .codex-acct at the profile root; every original
        // directory listing and source/settings byte must otherwise be identical.
        let mut expected = before;
        let root_entries = expected.get_mut(Path::new("<entries>")).unwrap();
        let mut names: Vec<String> =
            serde_json::from_slice(root_entries.as_ref().unwrap()).unwrap();
        names.push(".codex-acct".to_owned());
        names.sort();
        *root_entries = Some(serde_json::to_vec(&names).unwrap());
        assert!(
            r3_apply_profile(&profile) == expected,
            "unwire changed original profile bytes"
        );
        assert!(core.try_wait().unwrap().is_none());
        drop(core);
    }
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4_wire_apply_quota_cooling_binary_regressions() {
    use qb_core::accounts::{
        AccountStore, Health, HealthReason, Provider, QuotaCooling, UserState,
    };

    let _serial = SERVE_SERIAL.lock().await;
    // A fixed 404 cannot clear cooling or race usage/profile response scripts.
    // Abort the synthetic server on assertion failure as well as normal exit.
    struct Upstream(tokio::task::JoinHandle<()>);
    impl Drop for Upstream {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    assert!(!matches!(address.port(), 10100 | 10101));
    let upstream = format!("http://{address}");
    let _upstream = Upstream(tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { axum::http::StatusCode::NOT_FOUND }),
        )
        .await
        .unwrap();
    }));

    for provider in [Provider::Claude, Provider::Codex] {
        for scenario in [
            "known-reset",
            "disabled",
            "needs-relogin",
            "missing",
            "resetless",
        ] {
            let home = r3_apply_fixture(&upstream);
            let cpa = home.path().join("synthetic-r3-cpa");
            let mut codex = cpa_fixture(1);
            codex["expired"] = serde_json::json!("2099-01-01T00:00:00Z");
            std::fs::write(cpa.join("codex.json"), serde_json::to_vec(&codex).unwrap()).unwrap();
            let now = chrono::Utc::now();
            let reset = now + chrono::Duration::hours(2);
            {
                let store = AccountStore::acquire(home.path()).unwrap();
                qb_core::accounts::import::run(
                    &store,
                    &cpa,
                    &["codex:synthetic@example.invalid".to_owned()],
                    false,
                )
                .unwrap();
                let account = store
                    .list()
                    .unwrap()
                    .into_iter()
                    .find(|a| a.provider == provider)
                    .unwrap();
                if scenario == "missing" {
                    // Only this fixture's generated account file is removed;
                    // the other provider stays ready to check provider isolation.
                    std::fs::remove_file(
                        home.path()
                            .join("accounts")
                            .join(format!("{}.json", account.id)),
                    )
                    .unwrap();
                } else {
                    store
                        .update_metadata(&account.id, |a| {
                            a.health = Health::Cooling {
                                reason: HealthReason::Quota,
                                until: reset,
                                scope: "account".into(),
                            };
                            a.quota_cooling = (scenario != "resetless").then(|| QuotaCooling {
                                window: "5h".into(),
                                reset_at: reset,
                                started_at: now,
                            });
                            if scenario == "disabled" {
                                a.user_state = UserState::Disabled;
                            } else if scenario == "needs-relogin" {
                                a.health = Health::NeedsRelogin {
                                    reason: "synthetic-r4".into(),
                                    since: now,
                                };
                            }
                        })
                        .unwrap();
                }
            }
            r3_claude_launcher_fixture(home.path());
            let profile = r3_profile(home.path()).canonicalize().unwrap();
            let before = r3_apply_profile(&profile);
            let config_before = std::fs::read(home.path().join("config.toml")).unwrap();
            let config = qb_core::config::Config::load(home.path()).unwrap();
            assert!(!matches!(config.server.admin_port, 10100 | 10101));
            assert!(!matches!(config.server.data_port, 10100 | 10101));
            // All metadata edits precede the running core's credential lease.
            let core = r2a_core_in(home.path(), &profile).await;
            tokio::net::TcpStream::connect(("127.0.0.1", config.server.data_port))
                .await
                .unwrap();
            for mode in ["default", "dedicated"] {
                let (claude, codex) = if provider == Provider::Claude {
                    (mode, "none")
                } else {
                    ("none", mode)
                };
                let output = r3_apply_command(home.path())
                    .env("PATH", profile.join("AppData/Roaming/npm"))
                    .args([
                        "wire",
                        "--apply",
                        "--claude-mode",
                        claude,
                        "--codex-mode",
                        codex,
                    ])
                    .bounded_output()
                    .unwrap();
                let text = r3_apply_output(home.path(), &output);
                let accepted = scenario == "known-reset" && mode == "dedicated";
                assert_eq!(
                    output.status.success(),
                    accepted,
                    "{provider:?}/{scenario}/{mode}: {text}"
                );
                assert!(core.try_wait().unwrap().is_none());
                if accepted {
                    let name = if provider == Provider::Claude {
                        "Claude"
                    } else {
                        "Codex"
                    };
                    assert!(
                        text.contains(&format!(
                            "경고: 지금은 모든 {name} 계정이 한도에 걸려 있습니다"
                        )),
                        "{text}"
                    );
                    assert!(
                        text.contains(&format!(
                            "{}에 풀립니다",
                            reset.with_timezone(&chrono::Local).format("%H:%M")
                        )),
                        "{text}"
                    );
                    assert!(home.path().join("journal/wiring.json").is_file());
                    let (launcher, settings) = if provider == Provider::Claude {
                        ("claude-qb.cmd", ".claude-qb/settings.json")
                    } else {
                        ("codex-qb.cmd", ".codex-acct/qb/config.toml")
                    };
                    assert!(profile.join("AppData/Roaming/npm").join(launcher).is_file());
                    assert!(profile.join(settings).is_file());
                } else {
                    assert!(text.contains("활성 계정"), "{text}");
                    assert!(!text.contains("에 풀립니다"), "{text}");
                    assert!(
                        r3_apply_profile(&profile) == before,
                        "refusal changed client files"
                    );
                    assert!(
                        std::fs::read(home.path().join("config.toml")).unwrap() == config_before
                    );
                    assert!(!home.path().join("journal").exists());
                    assert!(!profile.join(".codex-acct").exists());
                    assert!(!profile.join(".claude-qb").exists());
                }
            }
            drop(core);
        }
    }
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_wire_apply_refuses_missing_or_unhealthy_core_without_mutation() {
    let _serial = SERVE_SERIAL.lock().await;
    let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
    for unhealthy in [false, true] {
        for mode in ["none", "dedicated"] {
            let home = r3_apply_fixture(&fake.url);
            let server = if unhealthy {
                // Explicit 503 exercises the non-success health response. The
                // two provider acceptance tests above use a spawned real core.
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port();
                let config = home.path().join("config.toml");
                let text = std::fs::read_to_string(&config).unwrap();
                let old = qb_core::config::Config::load(home.path()).unwrap();
                std::fs::write(
                    config,
                    text.replace(
                        &format!("admin_port={}", old.server.admin_port),
                        &format!("admin_port={port}"),
                    ),
                )
                .unwrap();
                let secrets = qb_core::local_secrets::load_existing(home.path()).unwrap();
                Some(std::thread::spawn(move || {
                    mock_response(
                        &listener,
                        std::time::Instant::now() + Duration::from_secs(5),
                        "/admin/v1/health",
                        "503 Service Unavailable",
                        "{}",
                        Some(&secrets.admin_token),
                    )
                }))
            } else {
                None
            };
            // No real core is running here, so whole-home equality is safe.
            let before = r3_tree(home.path());
            let output = r3_apply_command(home.path())
                .args([
                    "wire",
                    "--claude-mode",
                    "default",
                    "--apply",
                    "--codex-mode",
                    mode,
                ])
                .bounded_output()
                .unwrap();
            if let Some(server) = server {
                server.join().unwrap().unwrap();
            }
            let text = r3_apply_output(home.path(), &output);
            assert!(!output.status.success());
            assert!(text.contains("정상 상태의 코어"), "{text}");
            assert!(
                r3_tree(home.path()) == before,
                "health refusal mutated fixture"
            );
        }
    }
}

#[cfg(feature = "phase0")]
#[tokio::test]
async fn phase0_cli_capture_and_replay_print_counts_and_summary_only() {
    let _serial = SERVE_SERIAL.lock().await;
    let root = fixture();
    let home = root.path().join("home");
    let cpa = root.path().join("cpa");
    let captures = root.path().join("captures");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cpa).unwrap();
    std::fs::create_dir_all(&captures).unwrap();
    std::fs::write(
        cpa.join("codex.json"),
        serde_json::to_vec(&cpa_fixture(1)).unwrap(),
    )
    .unwrap();
    // Catalog polling must not consume or appear as an inference request.
    struct Upstream(tokio::task::JoinHandle<()>);
    impl Drop for Upstream {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let fake = qb_testkit::ScriptedState::default();
    let app = fake.router().route(
        "/models",
        axum::routing::get(|| async {
            axum::Json(serde_json::json!({"models":[{"slug":"fixture"}]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    let _upstream = Upstream(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let admin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data.local_addr().unwrap().port();
    let admin_port = admin.local_addr().unwrap().port();
    std::fs::write(home.join("config.toml"), format!("[server]\ndata_port={data_port}\nadmin_port={admin_port}\n[upstream]\ncodex_base='{}'\n", upstream)).unwrap();
    drop((data, admin));
    let output = command(&home)
        .args(["accounts", "import", "cpa", "--dir"])
        .arg(&cpa)
        .args(["--activate", "codex:synthetic@example.invalid"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success());
    let account = qb_core::accounts::AccountStore::list_metadata(&home)
        .unwrap()
        .remove(0);
    let stderr_path = home.join("serve.stderr");
    let _core = Core::spawn(
        command(&home)
            .args(["serve", "--capture-bodies-dir"])
            .arg(&captures)
            .args(["--capture-bodies-limit", "1"])
            .stdout(Stdio::null())
            .stderr(Stdio::from(std::fs::File::create(&stderr_path).unwrap()))
            .stdin(Stdio::null()),
    )
    .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mut ready = false;
    for _ in 0..100 {
        if client
            .get(format!("http://127.0.0.1:{admin_port}/admin/v1/health"))
            .send()
            .await
            .is_ok()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready);
    assert!(
        std::fs::read_to_string(stderr_path)
            .unwrap()
            .contains("대화 내용")
    );
    let key = std::fs::read_to_string(home.join("client.key")).unwrap();
    let body = r#"{"input":[{"type":"reasoning","encrypted_content":"synthetic-encrypted"},{"type":"message","content":[{"type":"input_text","text":"synthetic conversation"}]}]}"#;
    client
        .post(format!("http://127.0.0.1:{data_port}/v1/responses"))
        .bearer_auth(key.trim())
        .body(body)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let capture = std::fs::read_dir(&captures)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut replay = command(&home);
    replay
        .current_dir(&captures)
        .args(["phase0", "replay", "--capture"])
        .arg(capture.file_name().unwrap())
        .args(["--account", &account.id, "--strip", "reasoning"]);
    let output = tokio::task::spawn_blocking(move || replay.bounded_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["encrypted_content"]["reasoning"], 1);
    assert_eq!(lines[1]["strip_encrypted"], "reasoning");
    assert_eq!(lines[1]["status"], 200);
    assert_eq!(lines[1]["account"], account.id);
    for forbidden in [
        "synthetic conversation",
        "synthetic-encrypted",
        "fake-access",
        "fake-refresh",
        key.trim(),
    ] {
        assert!(!text.contains(forbidden));
    }
    let requests = fake.requests();
    let sent: Vec<_> = requests
        .iter()
        .filter(|request| {
            request.method == reqwest::Method::POST && request.path_and_query == "/responses"
        })
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].body.as_ref(), body.as_bytes());
    let stripped: serde_json::Value = serde_json::from_slice(&sent[1].body).unwrap();
    assert_eq!(stripped["input"].as_array().unwrap().len(), 1);
    let expected = serde_json::json!({"input":[{"type":"message","content":[{"type":"input_text","text":"synthetic conversation"}]}]});
    assert_eq!(stripped, expected);
    assert_eq!(
        sent[1].body.as_ref(),
        serde_json::to_vec(&expected).unwrap()
    );
    assert_eq!(std::fs::read_dir(captures).unwrap().count(), 1);
}

fn cpa_fixture(version: u8) -> serde_json::Value {
    serde_json::json!({"type":"codex", "email":"synthetic@example.invalid", "account_id":"fake-account", "plan_type":"plus", "access_token":format!("fake-access-{version}"), "refresh_token":format!("fake-refresh-{version}"), "id_token":format!("fake-id-{version}"), "expired":format!("2030-01-0{version}T02:00:00Z"), "last_refresh":format!("2030-01-0{version}T01:00:00Z")})
}

fn run_import(home: &Path, dir: &Path, extra: &[&str]) -> String {
    let output = command(home)
        .args(["accounts", "import", "cpa", "--dir"])
        .arg(dir)
        .args(extra)
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        for secret in ["fake-access-", "fake-refresh-", "fake-id-"] {
            assert!(!text.contains(secret), "CLI leaked fixture token");
        }
    }
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn offline_online_import_and_admin_refusal() {
    let _serial = SERVE_SERIAL.lock().await;
    let root = fixture();
    let home = root.path().join("home");
    let cpa = root.path().join("cpa");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cpa).unwrap();
    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let admin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let data_port = data.local_addr().unwrap().port();
    let admin_port = admin.local_addr().unwrap().port();
    std::fs::write(
        home.join("config.toml"),
        format!("[server]\ndata_port = {data_port}\nadmin_port = {admin_port}\n"),
    )
    .unwrap();
    drop((data, admin));
    let file = cpa.join("original.json");
    std::fs::write(&file, serde_json::to_vec(&cpa_fixture(2)).unwrap()).unwrap();
    let preview = run_import(&home, &cpa, &["--dry-run"]);
    assert!(preview.contains("생성"));
    assert!(!home.join("accounts").exists());
    assert!(!home.join("logs").exists());
    let refused = command(&home)
        .args(["accounts", "import", "cpa", "--adopt", "--dir"])
        .arg(root.path().join("does-not-exist"))
        .bounded_output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("소유권 이전"));
    assert!(!home.join("accounts").exists());
    assert!(run_import(&home, &cpa, &[]).contains("비활성"));
    let core = Core::spawn(
        command(&home)
            .arg("serve")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null()),
    )
    .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{admin_port}/admin/v1");
    let mut ready = false;
    for _ in 0..100 {
        if client.get(format!("{base}/health")).send().await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready);
    let duplicate = command(&home).arg("serve").bounded_output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("계정 저장소"));
    let token = std::fs::read_to_string(home.join("admin.token")).unwrap();
    let adopted = client.post(format!("{base}/accounts/import")).bearer_auth(token.trim()).json(&serde_json::json!({"source":"cpa","mode":"adopted","dir":root.path().join("does-not-exist")})).send().await.unwrap();
    assert_eq!(adopted.status(), 400);
    assert!(adopted.text().await.unwrap().contains("소유권 이전"));
    let invalid = client
        .post(format!("{base}/accounts/import"))
        .bearer_auth(token.trim())
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), 400);
    let _: serde_json::Value = invalid.json().await.unwrap();
    std::fs::write(&file, serde_json::to_vec(&cpa_fixture(1)).unwrap()).unwrap();
    let older = run_import(
        &home,
        &cpa,
        &["--activate", "codex:synthetic@example.invalid"],
    );
    assert!(older.contains("활성"));
    assert!(older.contains("이전 토큰"));
    std::fs::remove_file(&file).unwrap();
    std::fs::write(
        cpa.join("renamed.json"),
        serde_json::to_vec(&cpa_fixture(3)).unwrap(),
    )
    .unwrap();
    let updated = run_import(&home, &cpa, &[]);
    assert!(updated.contains("갱신"));
    let output = command(&home)
        .args(["accounts", "list"])
        .bounded_output()
        .unwrap();
    assert!(output.status.success());
    let listing = String::from_utf8(output.stdout).unwrap();
    assert!(listing.contains("활성"));
    assert!(listing.contains("연결"));
    assert!(listing.contains("준비됨"));
    assert!(!listing.contains('{'));
    assert!(!listing.contains("fake-access-"));
    let id = qb_core::accounts::AccountStore::list_metadata(&home).unwrap()[0]
        .id
        .clone();
    let mut events = client
        .get(format!("{base}/events"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), 200);
    assert!(
        events.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    for (action, expected) in [
        ("pause", "paused"),
        ("resume", "active"),
        ("disable", "disabled"),
        ("enable", "active"),
    ] {
        let mut cmd = command(&home);
        cmd.args(["accounts", action, &id]);
        let output = tokio::task::spawn_blocking(move || cmd.bounded_output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let state: serde_json::Value = client
            .get(format!("{base}/state"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state["accounts"][0]["user_state"], expected);
        assert_eq!(state["bindings"]["count"], 0);
        assert_eq!(state["data_port"], data_port);
        assert!(state["inflight"]["requests"].is_number());
        assert!(state["memory"]["private_bytes"].is_number());
        for forbidden in [
            "secret_dpapi_b64",
            "fake-access-",
            "fake-refresh-",
            "fake-id-",
        ] {
            assert!(!state.to_string().contains(forbidden));
        }
    }
    let mut status_command = command(&home);
    status_command.arg("status");
    let output = tokio::task::spawn_blocking(move || status_command.bounded_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("코어: 실행 중"));
    assert!(text.contains("CPA는 계속 실행되어야 합니다 (연결 계정 1개의 토큰 갱신)"));
    assert!(!text.contains("fake-access-"));
    let changed: serde_json::Value = tokio::time::timeout(Duration::from_secs(2), async {
        let mut pending = Vec::new();
        while let Some(chunk) = events.chunk().await.unwrap() {
            pending.extend_from_slice(&chunk);
            assert!(pending.len() <= 64 * 1024, "bounded synthetic admin SSE");
            while let Some(end) = pending.windows(2).position(|w| w == b"\n\n") {
                let frame = String::from_utf8(pending.drain(..end + 2).collect()).unwrap();
                // Activity can precede account_changed, and TCP chunks need not
                // coincide with complete events. Keep the actual named frame.
                if frame.lines().any(|line| line == "event: account_changed") {
                    let data = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap();
                    return serde_json::from_str(data).unwrap();
                }
            }
        }
        panic!("admin SSE ended before account_changed");
    })
    .await
    .unwrap();
    assert_eq!(changed["id"], id);
    let patch = client
        .patch(format!("{base}/accounts/{id}"))
        .bearer_auth(token.trim())
        .json(&serde_json::json!({"label":"합성 계정", "drain":true, "allow_credits":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(patch.status(), 200);
    let patch: serde_json::Value = patch.json().await.unwrap();
    assert_eq!(patch["label"], "합성 계정");
    assert_eq!(patch["drain"], true);
    assert_eq!(patch["allow_credits"], true);
    assert!(patch.get("source").is_none());
    let bad = client
        .patch(format!("{base}/accounts/{id}"))
        .bearer_auth(token.trim())
        .json(&serde_json::json!({"user_state":"disabled"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let unauthenticated = client.get(format!("{base}/state")).send().await.unwrap();
    assert_eq!(unauthenticated.status(), 401);
    let invalid_label = client
        .patch(format!("{base}/accounts/{id}"))
        .bearer_auth(token.trim())
        .json(&serde_json::json!({"label":"invalid\nlabel"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_label.status(), 400);
    let missing = client
        .post(format!("{base}/accounts/cx-missing/pause"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    std::fs::write(home.join("admin.token"), "synthetic-wrong-admin-token").unwrap();
    for args in [vec!["status"], vec!["accounts", "disable", &id]] {
        let mut cmd = command(&home);
        cmd.args(args);
        let output = tokio::task::spawn_blocking(move || cmd.bounded_output())
            .await
            .unwrap()
            .unwrap();
        assert!(!output.status.success());
    }
    assert_eq!(
        qb_core::accounts::AccountStore::list_metadata(&home).unwrap()[0].user_state,
        qb_core::accounts::UserState::Active
    );
    std::fs::write(home.join("admin.token"), &token).unwrap();
    drop(events);
    let accounts = qb_core::accounts::AccountStore::list_metadata(&home).unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(
        accounts[0].token_meta.expires_at.unwrap().to_rfc3339(),
        "2030-01-03T02:00:00+00:00"
    );
    let bytes = std::fs::read(
        home.join("accounts")
            .join(format!("{}.json", accounts[0].id)),
    )
    .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("fake-access-"));
    drop(core);
    let store = qb_core::accounts::AccountStore::acquire(&home).unwrap();
    assert_eq!(
        store.tokens(&accounts[0]).unwrap().access_token,
        "fake-access-3"
    );
}

#[test]
fn offline_status_and_actions_use_synthetic_metadata_and_quota() {
    fn status_cell<'a>(status: &'a str, id: &str, column: &str) -> &'a str {
        let header: Vec<_> = status
            .lines()
            .find(|line| line.starts_with("계정 ID\t"))
            .unwrap()
            .split('\t')
            .collect();
        let cells: Vec<_> = status
            .lines()
            .find(|line| line.starts_with(&format!("{id}\t")))
            .unwrap()
            .split('\t')
            .collect();
        assert_eq!(cells.len(), header.len());
        cells[header
            .iter()
            .position(|name| *name == column)
            .expect("status column")]
    }
    let _serial = SERVE_SERIAL.blocking_lock();
    let home = fixture();
    let cpa = home.path().join("cpa");
    std::fs::create_dir(&cpa).unwrap();
    std::fs::write(
        cpa.join("synthetic.json"),
        serde_json::to_vec(&cpa_fixture(1)).unwrap(),
    )
    .unwrap();
    let admin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "[server]\nadmin_port={}\n",
            admin.local_addr().unwrap().port()
        ),
    )
    .unwrap();
    drop(admin);
    run_import(home.path(), &cpa, &[]);
    let id = qb_core::accounts::AccountStore::list_metadata(home.path()).unwrap()[0]
        .id
        .clone();
    let health: qb_core::accounts::Health = serde_json::from_value(serde_json::json!({
        "kind":"cooling", "reason":"quota", "until":"2030-01-01T05:00:00Z", "scope":"account"
    }))
    .unwrap();
    {
        let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
        store
            .update_metadata(&id, |account| {
                account.health = health.clone();
                account.label = "합성 계정".into();
            })
            .unwrap();
    }
    std::fs::create_dir_all(home.path().join("state")).unwrap();
    std::fs::write(
        home.path().join("state/quota.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema":1, "accounts":{id.clone():{"windows":[
                {"name":"5h", "used_pct":37.5, "reset_at":"2030-01-01T05:00:00Z"},
                {"name":"7d", "used_pct":91.0, "reset_at":"2030-01-07T00:00:00Z"}
            ]}}
        }))
        .unwrap(),
    )
    .unwrap();
    for (action, expected) in [
        ("pause", qb_core::accounts::UserState::Paused),
        ("resume", qb_core::accounts::UserState::Active),
        ("disable", qb_core::accounts::UserState::Disabled),
        ("enable", qb_core::accounts::UserState::Active),
    ] {
        let output = command(home.path())
            .args(["accounts", action, &id])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let account = qb_core::accounts::AccountStore::list_metadata(home.path())
            .unwrap()
            .remove(0);
        assert_eq!(account.user_state, expected);
        assert_eq!(account.health, health);
    }
    let output = command(home.path()).arg("status").bounded_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status = String::from_utf8(output.stdout).unwrap();
    assert_eq!(status_cell(&status, &id, "출처"), "CPA 연결");
    assert_eq!(status_cell(&status, &id, "갱신 주체"), "CPA");
    for expected in [
        "중지됨",
        "CPA는 계속 실행되어야 합니다 (연결 계정 1개의 토큰 갱신)",
        "계정 한도 도달",
        "할당량 소진",
        "합성 계정",
        "62.5%",
        "9%",
        "2030-01-01T05:00:00Z",
        "2030-01-07T00:00:00Z",
    ] {
        assert!(status.contains(expected), "missing {expected}: {status}");
    }
    for forbidden in [
        "fake-access-",
        "fake-refresh-",
        "fake-id-",
        "secret_dpapi_b64",
    ] {
        assert!(!status.contains(forbidden));
    }
    // Offline snapshots use the same expiry display as the live admin response.
    std::fs::write(
        home.path().join("state/quota.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema":1, "accounts":{id.clone():{"windows":[
                {"name":"5h", "used_pct":100.0, "reset_at":"2000-01-01T05:00:00Z"},
                {"name":"7d", "used_pct":99.0, "reset_at":"2000-01-07T00:00:00Z"}
            ]}}
        }))
        .unwrap(),
    )
    .unwrap();
    let output = command(home.path()).arg("status").bounded_output().unwrap();
    assert!(output.status.success());
    let status = String::from_utf8(output.stdout).unwrap();
    assert_eq!(status_cell(&status, &id, "출처"), "CPA 연결");
    assert_eq!(status_cell(&status, &id, "갱신 주체"), "CPA");
    assert_eq!(status_cell(&status, &id, "5시간 남음"), "리셋됨");
    assert_eq!(status_cell(&status, &id, "7일 남음"), "리셋됨");
    assert!(!status.contains("100.0%"));
    assert!(!status.contains("99.0%"));
    for (health, pending, failures, expected) in [
        (
            serde_json::json!({"kind":"cooling", "reason":"auth", "until":"2000-01-01T00:00:00Z", "scope":"account"}),
            false,
            1,
            "인증 확인 대기",
        ),
        (
            serde_json::json!({"kind":"ready"}),
            false,
            1,
            "인증 확인 대기",
        ),
        (
            serde_json::json!({"kind":"ready"}),
            true,
            0,
            "인증 확인 대기",
        ),
        (serde_json::json!({"kind":"ready"}), false, 0, "준비됨"),
    ] {
        let health: qb_core::accounts::Health = serde_json::from_value(health).unwrap();
        {
            let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
            store
                .update_metadata(&id, |account| {
                    account.health = health.clone();
                    account.auth_probe_pending = pending;
                    account.auth_failures = failures;
                })
                .unwrap();
        }
        let output = command(home.path()).arg("status").bounded_output().unwrap();
        assert!(output.status.success());
        let status = String::from_utf8(output.stdout).unwrap();
        assert_eq!(status_cell(&status, &id, "출처"), "CPA 연결");
        assert_eq!(status_cell(&status, &id, "갱신 주체"), "CPA");
        assert_eq!(status_cell(&status, &id, "계정 상태"), expected);
    }
    let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
    let account_path = home.path().join("accounts").join(format!("{id}.json"));
    let before = std::fs::read(&account_path).unwrap();
    let output = command(home.path()).arg("status").bounded_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read(&account_path).unwrap(), before);
    let output = command(home.path())
        .args(["accounts", "disable", &id])
        .bounded_output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        store.list().unwrap()[0].user_state,
        qb_core::accounts::UserState::Active
    );
}

#[cfg(debug_assertions)]
fn r2a_fixture_account(home: &Path, owned: bool, upstream: &str) -> String {
    let cpa = home.join("synthetic-r2a-cpa");
    std::fs::create_dir_all(&cpa).unwrap();
    let mut value = cpa_fixture(1);
    value["expired"] = serde_json::json!("2099-01-01T00:00:00Z");
    value["last_refresh"] = serde_json::json!("2020-01-01T00:00:00Z");
    let file = cpa.join("fixture.json");
    std::fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let mut config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    config.push_str(&format!("[upstream]\ncodex_base={upstream:?}\nanthropic_base={upstream:?}\ncodex_usage_base={upstream:?}\nclaude_usage_base={upstream:?}\ncodex_token_endpoint={upstream:?}\nclaude_token_endpoint={upstream:?}\n"));
    std::fs::write(home.join("config.toml"), config).unwrap();
    let store = qb_core::accounts::AccountStore::acquire(home).unwrap();
    qb_core::accounts::import::run(&store, &cpa, &[], false).unwrap();
    let mut account = store.list().unwrap().remove(0);
    if owned {
        let tokens = store.tokens(&account).unwrap();
        account.source = qb_core::accounts::Source::Oauth;
        account = store
            .save(&account, &tokens, Some(account.generation))
            .unwrap();
    }
    std::fs::remove_file(file).unwrap();
    account.id
}

#[cfg(debug_assertions)]
async fn r2a_core(home: &Path) -> Core {
    r2a_core_in(home, &std::env::current_dir().unwrap()).await
}

#[cfg(debug_assertions)]
async fn r2a_core_in(home: &Path, cwd: &Path) -> Core {
    let core = Core::spawn(
        command(home)
            .current_dir(cwd)
            .arg("serve")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null()),
    )
    .unwrap();
    let config = qb_core::config::Config::load(home).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        assert!(core.try_wait().unwrap().is_none(), "synthetic core exited");
        let token = std::fs::read_to_string(home.join("admin.token")).unwrap_or_default();
        if let Ok(response) = client
            .get(format!(
                "http://127.0.0.1:{}/admin/v1/health",
                config.server.admin_port
            ))
            .bearer_auth(token.trim())
            .send()
            .await
            && response.status().is_success()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "synthetic core startup timeout"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    core
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2a_cli_adopts_offline_or_via_running_lease_owner_without_tokens() {
    let _serial = SERVE_SERIAL.lock().await;
    for online in [false, true] {
        let home = fixture();
        let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
        let id = r2a_fixture_account(home.path(), false, &fake.url);
        let before = qb_core::accounts::AccountStore::list_metadata(home.path())
            .unwrap()
            .remove(0);
        let core = if online {
            Some(r2a_core(home.path()).await)
        } else {
            None
        };
        let result = command(home.path())
            .args(["accounts", "adopt", &id, "--from", "store"])
            .bounded_output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains("직접 갱신으로 전환"));
        assert!(text.contains("저장된 토큰"));
        for secret in ["fake-access", "fake-refresh", "fake-id"] {
            assert!(!text.contains(secret));
        }
        let adopted = qb_core::accounts::AccountStore::list_metadata(home.path())
            .unwrap()
            .remove(0);
        assert_eq!(adopted.id, before.id);
        assert_eq!(adopted.identity, before.identity);
        assert_eq!(adopted.generation, before.generation + 1);
        assert_eq!(adopted.token_meta, before.token_meta);
        assert_eq!(adopted.user_state, qb_core::accounts::UserState::Disabled);
        assert!(matches!(
            adopted.source,
            qb_core::accounts::Source::Cpa {
                mode: qb_core::accounts::ImportMode::Adopted,
                ..
            }
        ));
        assert!(fake.state.requests().is_empty());
        drop(core);
        let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
        assert!(store.tokens(&adopted).unwrap().access_token == "fake-access-1");
    }
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2a_cli_adopts_relative_backup_from_client_cwd_online_and_offline() {
    let _serial = SERVE_SERIAL.lock().await;
    for online in [false, true] {
        let home = fixture();
        let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
        let id = r2a_fixture_account(home.path(), false, &fake.url);
        let core_cwd = home.path().join("core-cwd");
        let client_cwd = home.path().join("client-cwd");
        std::fs::create_dir_all(&core_cwd).unwrap();
        std::fs::create_dir_all(client_cwd.join("backups")).unwrap();
        assert!(!home.path().join("synthetic-r2a-cpa/fixture.json").exists());
        let mut backup = cpa_fixture(2);
        backup["expired"] = serde_json::json!("2099-01-01T00:00:00Z");
        backup["last_refresh"] = serde_json::json!("2021-01-01T00:00:00Z");
        std::fs::write(
            client_cwd.join("backups/latest.json"),
            serde_json::to_vec(&backup).unwrap(),
        )
        .unwrap();
        let core = if online {
            Some(r2a_core_in(home.path(), &core_cwd).await)
        } else {
            None
        };
        let result = command(home.path())
            .current_dir(&client_cwd)
            .args(["accounts", "adopt", &id, "--from", "backups/latest.json"])
            .bounded_output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("백업"));
        for bytes in [&result.stdout, &result.stderr] {
            let text = String::from_utf8_lossy(bytes);
            for secret in ["fake-access-", "fake-refresh-", "fake-id-"] {
                assert!(!text.contains(secret));
            }
        }
        assert!(fake.state.requests().is_empty());
        drop(core);
        let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
        let account = store.load(&id).unwrap();
        let tokens = store.tokens(&account).unwrap();
        assert!(tokens.access_token == "fake-access-2");
        assert!(tokens.refresh_token == "fake-refresh-2");
    }
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2a_cli_refreshes_disabled_owned_account_online_and_offline() {
    let _serial = SERVE_SERIAL.lock().await;
    for online in [false, true] {
        let home = fixture();
        let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
        let id = r2a_fixture_account(home.path(), true, &fake.url);
        fake.state.push(qb_testkit::ScriptedResponse::json(reqwest::StatusCode::OK,
            r#"{"access_token":"synthetic-cli-rotated-access","refresh_token":"synthetic-cli-rotated-refresh","expires_in":3600}"#));
        let core = if online {
            Some(r2a_core(home.path()).await)
        } else {
            None
        };
        let result = command(home.path())
            .args(["accounts", "refresh", &id])
            .bounded_output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains("갱신 완료"));
        for secret in ["synthetic-cli-rotated", "fake-access", "fake-refresh"] {
            assert!(!text.contains(secret));
        }
        assert_eq!(fake.state.requests().len(), 1);
        let account = qb_core::accounts::AccountStore::list_metadata(home.path())
            .unwrap()
            .remove(0);
        assert_eq!(account.user_state, qb_core::accounts::UserState::Disabled);
        assert_eq!(account.source, qb_core::accounts::Source::Oauth);
        assert!(!account.token_meta.refresh_uncertain);
        assert!(
            std::time::SystemTime::from(account.token_meta.expires_at.unwrap())
                > std::time::SystemTime::now()
        );
        drop(core);
        let store = qb_core::accounts::AccountStore::acquire(home.path()).unwrap();
        assert!(store.tokens(&account).unwrap().access_token == "synthetic-cli-rotated-access");
    }
}

// R3 Claude opt-in: fake PATH entries are never executed by wire.
fn r3_claude_command(home: &Path) -> Command {
    let profile = r3_profile(home).canonicalize().unwrap();
    let mut command = r3_wire_command(home);
    command
        .env("PATH", profile.join("AppData/Roaming/npm"))
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD");
    command
}

fn r3_claude_launcher_fixture(home: &Path) -> std::path::PathBuf {
    let npm = r3_profile(home).join("AppData/Roaming/npm");
    std::fs::create_dir_all(&npm).unwrap();
    let command = npm.join("claude.cmd");
    std::fs::write(
        &command,
        b"@echo off\r\nrem synthetic command: must not execute during cutover\r\nexit /b 93\r\n",
    )
    .unwrap();
    command.canonicalize().unwrap()
}

#[test]
fn r3_claude_dedicated_default_preview_writes_nothing_and_preserves_default_settings() {
    let home = r3_wire_fixture(false);
    r3_claude_launcher_fixture(home.path());
    let before = r3_tree(home.path());
    for mode in [None, Some("dedicated")] {
        let mut command = r3_claude_command(home.path());
        command.args(["wire", "--codex-mode", "none"]);
        if let Some(mode) = mode {
            command.args(["--claude-mode", mode]);
        }
        let output = command.bounded_output().unwrap();
        let text = r3_output(&output);
        assert!(output.status.success(), "{text}");
        for expected in [
            "claude-qb.cmd",
            ".claude-qb",
            "--settings",
            "<client key>",
            "CLAUDE_CODE_DISABLE_TERMINAL_TITLE",
        ] {
            assert!(text.contains(expected), "missing preview {expected}");
        }
        assert!(
            r3_tree(home.path()) == before,
            "dedicated Claude preview wrote files"
        );
    }
}

#[test]
fn r3_claude_dedicated_missing_command_and_invalid_mode_refuse_without_writes() {
    let home = r3_wire_fixture(false);
    std::fs::create_dir_all(r3_profile(home.path()).join("AppData/Roaming/npm")).unwrap();
    let before = r3_tree(home.path());
    let output = r3_claude_command(home.path())
        .args(["wire", "--codex-mode", "none"])
        .bounded_output()
        .unwrap();
    let text = r3_output(&output);
    assert!(!output.status.success());
    assert!(text.contains("Claude") || text.contains("claude"), "{text}");
    let output = r3_claude_command(home.path())
        .args(["wire", "--claude-mode", "invalid"])
        .bounded_output()
        .unwrap();
    let text = r3_output(&output);
    assert_eq!(output.status.code(), Some(2));
    assert!(text.contains("--claude-mode"));
    assert!(
        r3_tree(home.path()) == before,
        "Claude refusal changed fixture"
    );
}

#[test]
fn r3_claude_none_skips_missing_claude_settings_and_command() {
    let home = r3_wire_fixture(true);
    std::fs::remove_file(r3_profile(home.path()).join(".claude/settings.json")).unwrap();
    let before = r3_tree(home.path());
    let output = r3_claude_command(home.path())
        .args(["wire", "--codex-mode", "dedicated", "--claude-mode", "none"])
        .bounded_output()
        .unwrap();
    let text = r3_output(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("codex-qb.cmd"));
    assert!(!text.contains("claude-qb.cmd"));
    assert!(
        r3_tree(home.path()) == before,
        "Claude none preview wrote fixture"
    );
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_claude_dedicated_apply_real_core_exact_payload_launcher_and_round_trip() {
    let _serial = SERVE_SERIAL.lock().await;
    let fake = qb_testkit::ScriptedUpstream::start().await.unwrap();
    let home = r3_apply_fixture(&fake.url);
    let resolved = r3_claude_launcher_fixture(home.path());
    let profile = r3_profile(home.path()).canonicalize().unwrap();
    let before = r3_apply_profile(&profile);
    let source_before = std::fs::read(profile.join(".claude/settings.json")).unwrap();
    let core = r2a_core_in(home.path(), &profile).await;
    r3_apply_core_state(home.path(), 0).await;
    let output = r3_claude_command(home.path())
        .args(["wire", "--apply", "--codex-mode", "none"])
        .bounded_output()
        .unwrap();
    let text = r3_apply_output(home.path(), &output);
    assert!(output.status.success(), "{text}");
    assert!(std::fs::read(profile.join(".claude/settings.json")).unwrap() == source_before);
    let settings = profile.join(".claude-qb/settings.json");
    let actual: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    let secrets = qb_core::local_secrets::load_existing(home.path()).unwrap();
    let config = qb_core::config::Config::load(home.path()).unwrap();
    let expected = serde_json::json!({"env":{
        "ANTHROPIC_BASE_URL":format!("http://127.0.0.1:{}",config.server.data_port),
        "ANTHROPIC_AUTH_TOKEN":secrets.client_key,
        "CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"1",
    }});
    assert!(
        actual == expected,
        "dedicated settings must contain exactly the three owned env entries"
    );
    let launcher = profile.join("AppData/Roaming/npm/claude-qb.cmd");
    let text = std::fs::read_to_string(&launcher).unwrap();
    // The exact resolved fixture command is journaled; no ambient Claude process runs.
    let resolved_text = resolved.to_string_lossy();
    assert!(
        text.contains(resolved_text.as_ref())
            || text.contains(resolved_text.trim_start_matches(r"\\?\"))
    );
    assert!(text.contains("launch-client --command"));
    assert!(text.contains("--settings \"%USERPROFILE%\\.claude-qb\\settings.json\" -- %*"));
    assert!(
        !text.contains(&secrets.client_key),
        "launcher must not contain client key"
    );
    assert!(
        std::fs::read_to_string(&resolved)
            .unwrap()
            .contains("exit /b 93")
    );
    let journal = std::fs::read_to_string(home.path().join("journal/wiring.json")).unwrap();
    assert!(
        !journal.contains(&secrets.client_key),
        "journal plaintext key"
    );
    let output = r3_claude_command(home.path())
        .args(["unwire", "--apply"])
        .bounded_output()
        .unwrap();
    let text = r3_apply_output(home.path(), &output);
    assert!(output.status.success(), "{text}");
    assert!(!settings.exists() && !launcher.exists());
    assert!(std::fs::read(profile.join(".claude/settings.json")).unwrap() == source_before);
    assert!(
        r3_apply_profile(&profile) == before,
        "Claude dedicated round trip changed profile"
    );
    assert!(core.try_wait().unwrap().is_none());
}
