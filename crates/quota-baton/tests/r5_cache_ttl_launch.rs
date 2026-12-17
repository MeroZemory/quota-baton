#![cfg(windows)]
//! R5 launcher-level acceptance (design 6.1 A5-A7, A15-A17): the real
//! `launch-client` binary starts a recording fake `claude.cmd` with temporary
//! homes. Nothing reaches a provider; no real profile or setting is read.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const TTL: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";
const MARK: &str = "QB_PROMPT_CACHE_TTL_SOURCE";
const SUB: &str = "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL";
const EN1H: &str = "ENABLE_PROMPT_CACHING_1H";
const FORCE: &str = "FORCE_PROMPT_CACHING_5M";
const RECORDED: [&str; 5] = [TTL, MARK, SUB, EN1H, FORCE];

/// The fake records only the five variable values, then exits with 7.
const FAKE: &str = "@echo off\r\n\
>\"%~dp0env.txt\" (\r\n\
echo CLAUDE_CODE_PROMPT_CACHE_TTL=[%CLAUDE_CODE_PROMPT_CACHE_TTL%]\r\n\
echo QB_PROMPT_CACHE_TTL_SOURCE=[%QB_PROMPT_CACHE_TTL_SOURCE%]\r\n\
echo CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL=[%CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL%]\r\n\
echo ENABLE_PROMPT_CACHING_1H=[%ENABLE_PROMPT_CACHING_1H%]\r\n\
echo FORCE_PROMPT_CACHING_5M=[%FORCE_PROMPT_CACHING_5M%]\r\n\
)\r\n\
exit /b 7\r\n";

struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

type Env = BTreeMap<&'static str, String>;

impl Case {
    fn new(decision: Option<&str>) -> Self {
        let sandbox =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.sandbox/r5-cache-ttl-tests");
        fs::create_dir_all(&sandbox).unwrap();
        let dir = tempfile::tempdir_in(fs::canonicalize(sandbox).unwrap()).unwrap();
        let root = dir.path().to_path_buf();
        for sub in [
            "qb/journal",
            "profile/.claude",
            "profile/.claude-qb",
            "work",
            "managed",
            "bin",
        ] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        fs::write(root.join("bin/claude.cmd"), FAKE).unwrap();
        fs::write(
            root.join("profile/.claude-qb/settings.json"),
            br#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9"}}"#,
        )
        .unwrap();
        let case = Self { _dir: dir, root };
        case.journal(|m| {
            if let Some(decision) = decision {
                m["claude_main_cache_ttl"] = decision.into();
            }
        });
        case
    }

    /// A synthetic completed dedicated Claude journal. Its one entry is the
    /// dedicated settings file, recorded as a completed install records it.
    fn journal(&self, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut m = serde_json::json!({
            "schema": 3,
            "mode": "none",
            "claude_mode": "dedicated",
            "home": self.root.join("profile/.codex-acct/qb"),
            "npm": self.root.join("bin"),
            "claude": self.root.join("profile/.claude/settings.json"),
            "claude_before": "",
            "claude_after": "",
            "claude_original": "",
            "claude_payload": "",
            "claude_identity": null,
            "claude_restored": false,
            "autostart": null,
            "tasks": [],
            "optional_restored": false,
            "retained": false,
            "install_completed": true,
            "entries": [{
                "path": self.root.join("profile/.claude-qb/settings.json"),
                "kind": "File",
                "target": null,
                "hash": "",
                "identity": null,
                "pending_identity": null,
                "pending": null,
                "payload": null,
                "done": true,
                "removed": false,
            }],
        });
        edit(&mut m);
        fs::write(
            self.path("qb/journal/wiring.json"),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn settings(&self) -> PathBuf {
        self.path("profile/.claude-qb/settings.json")
    }

    /// All user-visible configuration the launcher may read (I1).
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        for top in ["profile", "work", "managed", "qb/journal"] {
            let mut stack = vec![self.path(top)];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        stack.push(path);
                    } else {
                        out.insert(path.clone(), fs::read(&path).unwrap());
                    }
                }
            }
        }
        out
    }

    fn launch(&self, env: &Env, cwd: &str, args: &[&str]) -> Env {
        self.launch_with(env, cwd, args, &self.settings(), &[])
    }

    fn launch_with(
        &self,
        env: &Env,
        cwd: &str,
        args: &[&str],
        settings: &Path,
        extra: &[(&str, PathBuf)],
    ) -> Env {
        let before = self.snapshot();
        let _ = fs::remove_file(self.path("bin/env.txt"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_quota-baton"));
        command
            .arg("launch-client")
            .arg("--command")
            .arg(self.path("bin/claude.cmd"))
            .arg("--settings")
            .arg(settings)
            .arg("--")
            .args(args)
            .current_dir(self.path(cwd))
            .env("QB_HOME", self.path("qb"))
            .env("USERPROFILE", self.path("profile"))
            .env("HOME", self.path("profile"))
            .env("ProgramW6432", self.path("managed"))
            .env("ProgramFiles", self.path("managed"))
            .env_remove("CLAUDE_CONFIG_DIR");
        for name in RECORDED {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        for (name, value) in extra {
            command.env(name, value);
        }
        let status = command.status().unwrap();
        assert_eq!(status.code(), Some(7), "child exit code is passed through");
        assert_eq!(before, self.snapshot(), "no setting file changes (I1)");
        let text = fs::read_to_string(self.path("bin/env.txt")).unwrap();
        let mut seen = Env::new();
        for line in text.lines() {
            let (name, value) = line.trim().split_once('=').unwrap();
            let value = value.trim_start_matches('[').trim_end_matches(']');
            let name = RECORDED.into_iter().find(|n| *n == name).unwrap();
            if !value.is_empty() {
                seen.insert(name, value.to_string());
            }
        }
        seen
    }
}

fn env(pairs: &[(&'static str, &str)]) -> Env {
    pairs.iter().map(|(n, v)| (*n, v.to_string())).collect()
}

fn injected() -> Env {
    env(&[(TTL, "1h"), (MARK, "launcher")])
}

#[test]
fn a5_decision_1h_without_any_choice_injects_main_ttl_only() {
    let case = Case::new(Some("1h"));
    assert_eq!(case.launch(&Env::new(), "work", &[]), injected());
    // That the launcher's own environment stays unchanged cannot be seen from this
    // separate process; `launcher_label` tests it in-process
    // (`run_claude_changes_the_cache_ttl_environment_of_the_child_only`).
}

#[test]
fn a6_every_visible_user_choice_wins_for_5m_and_1h() {
    for value in ["5m", "1h"] {
        let case = Case::new(Some("1h"));
        // Environment variables: kept as given, never marked.
        for (name, given) in [(FORCE, "1"), (TTL, value), (EN1H, "1")] {
            let input = env(&[(name, given)]);
            assert_eq!(case.launch(&input, "work", &[]), input, "{name}");
        }
        let key = format!(r#"{{"promptCacheTtl":"{value}"}}"#);
        let block = format!(r#"{{"env":{{"{TTL}":"{value}"}}}}"#);
        let files: Vec<(&str, String)> = vec![
            ("profile/.claude/settings.json", key.clone()),
            ("profile/.claude/settings.json", block.clone()),
            ("work/.claude/settings.json", key.clone()),
            ("work/.claude/settings.local.json", block.clone()),
            ("profile/.claude-qb/settings.json", key.clone()),
            ("profile/.claude-qb/settings.json", block.clone()),
            ("managed/ClaudeCode/managed-settings.json", key.clone()),
            (
                "managed/ClaudeCode/managed-settings.d/10-ttl.json",
                key.clone(),
            ),
            ("profile/.claude/remote-settings.json", key.clone()),
        ];
        for (rel, content) in files {
            let path = case.path(rel);
            let old = fs::read(&path).ok();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &content).unwrap();
            assert_eq!(case.launch(&Env::new(), "work", &[]), Env::new(), "{rel}");
            match old {
                Some(old) => fs::write(&path, old).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
        }
        // User settings moved with CLAUDE_CONFIG_DIR.
        let moved = case.path("moved");
        fs::create_dir_all(&moved).unwrap();
        fs::write(moved.join("settings.json"), &key).unwrap();
        assert_eq!(
            case.launch_with(
                &Env::new(),
                "work",
                &[],
                &case.settings(),
                &[("CLAUDE_CONFIG_DIR", moved.clone())]
            ),
            Env::new()
        );
        fs::remove_dir_all(&moved).unwrap();
        for args in [
            &["--settings", "x.json"][..],
            &["--settings=x.json"],
            &["--setting-sources", "user"],
        ] {
            assert_eq!(
                case.launch(&Env::new(), "work", args),
                Env::new(),
                "{args:?}"
            );
        }
        // Every source restored: the launcher injects again.
        assert_eq!(case.launch(&Env::new(), "work", &[]), injected());
    }
}

#[test]
fn a7_undecidable_or_unavailable_wiring_never_injects_and_still_runs() {
    let case = Case::new(Some("1h"));
    for rel in [
        "profile/.claude/settings.json",
        "work/.claude/settings.json",
        "work/.claude/settings.local.json",
        "profile/.claude-qb/settings.json",
    ] {
        let path = case.path(rel);
        let old = fs::read(&path).ok();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for broken in [&b"{not json"[..], b"[]", br#"{"env":"x"}"#] {
            fs::write(&path, broken).unwrap();
            assert_eq!(case.launch(&Env::new(), "work", &[]), Env::new(), "{rel}");
        }
        match old {
            Some(old) => fs::write(&path, old).unwrap(),
            None => fs::remove_file(&path).unwrap(),
        }
    }
    // A directory where a project settings file should be cannot be read.
    fs::create_dir_all(case.path("work/.claude/settings.json")).unwrap();
    assert_eq!(case.launch(&Env::new(), "work", &[]), Env::new());
    fs::remove_dir(case.path("work/.claude/settings.json")).unwrap();

    let edits: [fn(&mut serde_json::Value); 5] = [
        |m: &mut serde_json::Value| {
            m.as_object_mut()
                .unwrap()
                .remove("claude_main_cache_ttl")
                .map(drop)
                .unwrap()
        },
        |m: &mut serde_json::Value| m["claude_main_cache_ttl"] = "default".into(),
        |m: &mut serde_json::Value| m["install_completed"] = false.into(),
        |m: &mut serde_json::Value| m["retained"] = true.into(),
        |m: &mut serde_json::Value| m["claude_mode"] = "default".into(),
    ];
    for edit in edits {
        case.journal(|m| {
            m["claude_main_cache_ttl"] = "1h".into();
            edit(m)
        });
        assert_eq!(case.launch(&Env::new(), "work", &[]), Env::new());
    }
    fs::write(case.path("qb/journal/wiring.json"), b"{broken").unwrap();
    assert_eq!(case.launch(&Env::new(), "work", &[]), Env::new());
    fs::remove_file(case.path("qb/journal/wiring.json")).unwrap();
    assert_eq!(case.launch(&Env::new(), "work", &[]), Env::new());
    case.journal(|m| m["claude_main_cache_ttl"] = "1h".into());
    let other = case.path("profile/other-settings.json");
    fs::write(&other, b"{}").unwrap();
    assert_eq!(
        case.launch_with(&Env::new(), "work", &[], &other, &[]),
        Env::new()
    );
    assert_eq!(case.launch(&Env::new(), "work", &[]), injected());
}

/// One nesting level: the inner launcher receives the outer child's env.
fn nested(case: &Case, outer: &Env, cwd: &str, args: &[&str]) -> Env {
    case.launch(outer, cwd, args)
}

#[test]
fn a15_a17_nested_launches_rejudge_the_marked_value_at_every_level() {
    let case = Case::new(Some("1h"));
    fs::create_dir_all(case.path("work/inner/.claude")).unwrap();
    let outer = case.launch(&Env::new(), "work", &[]);
    assert_eq!(outer, injected());
    let mut level = outer.clone();
    for depth in 1..=2 {
        // (1) project 5m in the inner folder: both variables are removed.
        fs::write(
            case.path("work/inner/.claude/settings.json"),
            br#"{"promptCacheTtl":"5m"}"#,
        )
        .unwrap();
        assert_eq!(
            nested(&case, &level, "work/inner", &[]),
            Env::new(),
            "depth {depth}"
        );
        fs::remove_file(case.path("work/inner/.claude/settings.json")).unwrap();
        // (3) inner --settings: both removed.
        assert_eq!(
            nested(&case, &level, "work/inner", &["--settings", "x.json"]),
            Env::new()
        );
        // (2) decision default after the outer launch: both removed.
        case.journal(|m| m["claude_main_cache_ttl"] = "default".into());
        assert_eq!(nested(&case, &level, "work/inner", &[]), Env::new());
        // Decision 1h and no choice again: re-injected.
        case.journal(|m| m["claude_main_cache_ttl"] = "1h".into());
        level = nested(&case, &level, "work/inner", &[]);
        assert_eq!(level, injected(), "depth {depth}");
    }
}

#[test]
fn a16_values_changed_under_the_marker() {
    let case = Case::new(Some("1h"));
    // Marker with a user 5m: not injected, 5m kept, marker removed.
    let input = env(&[(TTL, "5m"), (MARK, "launcher")]);
    assert_eq!(case.launch(&input, "work", &[]), env(&[(TTL, "5m")]));
    // Marker only: marker removed, then judged again (injects).
    assert_eq!(
        case.launch(&env(&[(MARK, "launcher")]), "work", &[]),
        injected()
    );
    // Marked 1h plus FORCE: not injected; marked pair removed, FORCE kept.
    let input = env(&[(TTL, "1h"), (MARK, "launcher"), (FORCE, "1")]);
    assert_eq!(case.launch(&input, "work", &[]), env(&[(FORCE, "1")]));
    // Same with decision default.
    case.journal(|m| m["claude_main_cache_ttl"] = "default".into());
    assert_eq!(case.launch(&injected(), "work", &[]), Env::new());
    assert_eq!(case.launch(&input, "work", &[]), env(&[(FORCE, "1")]));
}
