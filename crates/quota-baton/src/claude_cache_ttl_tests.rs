//! R5 decision tests. The exhaustive test ports the formal R5 decision model
//! and checks `decide` against it over the whole launch input space.
use super::*;

const TTLS: [Option<&str>; 5] = [
    None,
    Some("force5m"),
    Some("ttl5m"),
    Some("ttl1h"),
    Some("en1h"),
];
const FILES: [Option<&str>; 5] = [None, Some("5m"), Some("1h"), Some("env5m"), Some("bad")];
const MANAGED: [Option<&str>; 4] = [None, Some("file5m"), Some("cache5m"), Some("live5m")];
const DEDS: [Option<&str>; 4] = [None, Some("5m"), Some("env5m"), Some("bad")];
const DECISIONS: [&str; 4] = ["absent", "1h", "default", "bad"];

/// Model state for one launch (`S` without the session fields).
#[derive(Clone, Copy, Debug)]
struct S {
    d: &'static str,
    user: Option<&'static str>,
    proj: Option<&'static str>,
    managed: Option<&'static str>,
    ded: Option<&'static str>,
    args: bool,
}

/// Model env: (ttl, marker, ghost "QB injected this value").
type MEnv = (Option<&'static str>, bool, bool);

fn settings_env_5m(s: &S) -> bool {
    [s.user, s.proj, s.ded].contains(&Some("env5m"))
}

fn effective_main(child: MEnv, s: &S) -> &'static str {
    let ttl = child.0;
    if ttl == Some("force5m") || settings_env_5m(s) {
        return "5m";
    }
    match ttl {
        Some("ttl5m") => return "5m",
        Some("ttl1h") => return "1h",
        _ => {}
    }
    if s.managed.is_some() || s.ded == Some("5m") || s.args {
        return "5m";
    }
    for file in [s.proj, s.user] {
        match file {
            Some("5m") => return "5m",
            Some("1h") => return "1h",
            _ => {}
        }
    }
    if ttl == Some("en1h") { "1h" } else { "5m" }
}

fn effective_subagent(child: MEnv) -> &'static str {
    match child.0 {
        Some("en1h") => "1h",
        _ => "5m",
    }
}

fn user_env(env: MEnv) -> MEnv {
    if env.2 {
        (None, false, false)
    } else {
        (env.0, false, false)
    }
}

fn file_choice(file: Option<&str>) -> bool {
    matches!(file, Some("5m" | "1h" | "env5m"))
}

fn truth_choice(s: &S, uenv: MEnv) -> bool {
    uenv.0.is_some()
        || file_choice(s.user)
        || file_choice(s.proj)
        || s.managed.is_some()
        || matches!(s.ded, Some("5m" | "env5m"))
        || s.args
}

fn observable_choice(s: &S, uenv: MEnv) -> bool {
    truth_choice(s, uenv)
        && !(s.managed == Some("live5m")
            && !(uenv.0.is_some()
                || file_choice(s.user)
                || file_choice(s.proj)
                || matches!(s.ded, Some("5m" | "env5m"))
                || s.args))
}

fn unknown_source(s: &S) -> bool {
    [s.user, s.proj, s.ded].contains(&Some("bad"))
}

/// The model's own launcher (`launch_child`), kept to compare structurally.
fn model_launch_child(s: &S, env: MEnv) -> (MEnv, bool) {
    let choice = (env.0.is_some() && !(env.0 == Some("ttl1h") && env.1))
        || s.args
        || file_choice(s.user)
        || file_choice(s.proj)
        || matches!(s.ded, Some("5m" | "env5m"))
        || matches!(s.managed, Some("file5m" | "cache5m"));
    if s.d == "1h" && !choice && !unknown_source(s) {
        return ((Some("ttl1h"), true, true), true);
    }
    if env.0 == Some("ttl1h") && env.1 {
        return ((None, false, false), false);
    }
    ((env.0, false, env.2), false)
}

fn file_state(file: Option<&str>) -> FileState {
    match file {
        None => FileState::Absent,
        Some("bad") => FileState::Unreadable,
        Some(_) => FileState::Choice,
    }
}

fn observed(s: &S, env: MEnv, project_slot: usize) -> Observed {
    let mut project = [FileState::Absent; 2];
    project[project_slot] = file_state(s.proj);
    Observed {
        wiring: match s.d {
            "absent" => Wiring::Decided(None),
            "1h" => Wiring::Decided(Some(MainCacheTtl::OneHour)),
            "default" => Wiring::Decided(Some(MainCacheTtl::Default)),
            _ => Wiring::Unavailable("배선 기록을 읽지 못함"),
        },
        env: EnvTtl {
            force_5m: env.0 == Some("force5m"),
            ttl: match env.0 {
                Some("ttl5m") => Some("5m".into()),
                Some("ttl1h") => Some("1h".into()),
                _ => None,
            },
            enable_1h: env.0 == Some("en1h"),
            marker: env.1.then(|| "launcher".into()),
        },
        user: file_state(s.user),
        project,
        managed: matches!(s.managed, Some("file5m" | "cache5m")),
        dedicated: match s.ded {
            None => FileState::NoChoice,
            other => file_state(other),
        },
        arguments: s.args,
    }
}

/// The implementation's launch, mapped back into model terms.
fn launch(s: &S, env: MEnv, project_slot: usize) -> (MEnv, bool) {
    let (_, child) = decide(&observed(s, env, project_slot));
    let out = match child {
        ChildEnv::Inject => (Some("ttl1h"), true, true),
        ChildEnv::RemoveInherited => (None, false, false),
        ChildEnv::RemoveMarker => (env.0, false, env.2),
        ChildEnv::Keep => env,
    };
    (out, child == ChildEnv::Inject)
}

/// `launch_checks` of the model, residuals E1 and E6 excluded as in B.3.
fn launch_checks(tag: &str, s: &S, env: MEnv, slot: usize, failures: &mut Vec<String>) {
    let (child, injected) = launch(s, env, slot);
    assert_eq!(
        (child, injected),
        model_launch_child(s, env),
        "{tag} {s:?} {env:?}"
    );
    let uenv = user_env(env);
    let eff = effective_main(child, s);
    let off = effective_main(uenv, s);
    let residual_export = env.0 == Some("ttl1h") && env.1 && !env.2;
    let mut fail = |what: &str| failures.push(format!("{what} {tag} {s:?} {env:?}"));
    if observable_choice(s, uenv) && eff != off && !residual_export {
        fail("I5/V2n visible choice hidden");
    }
    if s.d == "1h" && !truth_choice(s, uenv) && !unknown_source(s) && eff != "1h" {
        fail("I7 decision 1h but main is not 1h");
    }
    if s.d != "1h" && !truth_choice(s, uenv) && eff != off && !residual_export {
        fail("I3l/V3n inherited 1h survives a non-1h decision");
    }
    if effective_subagent(child) != effective_subagent(uenv) {
        fail("I7 sub-agent share changed");
    }
    if injected
        && (observable_choice(s, uenv) || unknown_source(s) || s.d != "1h")
        && !residual_export
    {
        fail("I9 injected while undecidable");
    }
}

/// Every child a launcher can hand to a nested claude-qb: its own marked 1h,
/// or an unmarked user value (the ghost is set only by an injection). The
/// test below checks that this set is closed under `launch`.
fn parents() -> Vec<MEnv> {
    let mut out = vec![(Some("ttl1h"), true, true)];
    out.extend(TTLS.iter().map(|ttl| (*ttl, false, false)));
    out
}

/// Nested input: inherited as is, or one TTL value re-exported by the user.
fn nested_inputs(parent: MEnv) -> Vec<MEnv> {
    let mut out = vec![parent];
    out.extend(
        TTLS.iter()
            .flatten()
            .map(|ttl| (Some(*ttl), parent.1, false)),
    );
    out
}

#[test]
fn b2_invariants_hold_over_the_whole_launch_space() {
    let mut failures = Vec::new();
    let mut checked = 0usize;
    for d in DECISIONS {
        for user in FILES {
            for proj in FILES {
                for managed in MANAGED {
                    for ded in DEDS {
                        for args in [false, true] {
                            let s = S {
                                d,
                                user,
                                proj,
                                managed,
                                ded,
                                args,
                            };
                            for slot in 0..2 {
                                for ttl in TTLS {
                                    launch_checks(
                                        "I5",
                                        &s,
                                        (ttl, false, false),
                                        slot,
                                        &mut failures,
                                    );
                                    assert!(
                                        parents()
                                            .contains(&launch(&s, (ttl, false, false), slot).0)
                                    );
                                    checked += 1;
                                    // I6: an environment variable always restores official behavior.
                                    if matches!(ttl, Some("ttl5m" | "force5m")) {
                                        let (child, _) = launch(&s, (ttl, false, false), slot);
                                        if effective_main(child, &s)
                                            != effective_main((ttl, false, false), &s)
                                        {
                                            failures.push(format!("I6 {s:?} {ttl:?}"));
                                        }
                                    }
                                }
                                for parent in parents() {
                                    for env in nested_inputs(parent) {
                                        launch_checks("V2n", &s, env, slot, &mut failures);
                                        assert!(parents().contains(&launch(&s, env, slot).0));
                                        checked += 1;
                                    }
                                }
                                // I6b: after `default` nothing is injected.
                                let t = S { d: "default", ..s };
                                for ttl in TTLS {
                                    if launch(&t, (ttl, false, false), slot).1 {
                                        failures.push(format!("I6b {s:?}"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures, first: {:?}",
        failures.len(),
        &failures[..failures.len().min(5)]
    );
    let parents_inputs: usize = parents().into_iter().map(|p| nested_inputs(p).len()).sum();
    assert_eq!(checked, 4 * 5 * 5 * 4 * 4 * 2 * 2 * (5 + parents_inputs));
}

#[test]
fn b2_mutant_without_marker_is_caught() {
    // The 4th-revision design (no marker) failed V2n: an inherited 1h hides a
    // nested project choice. The marker turns that into a removal.
    let s = S {
        d: "1h",
        user: None,
        proj: Some("5m"),
        managed: None,
        ded: None,
        args: false,
    };
    let unmarked = launch(&s, (Some("ttl1h"), false, true), 0).0;
    assert_eq!(
        effective_main(unmarked, &s),
        "1h",
        "without the marker the value is kept"
    );
    let marked = launch(&s, (Some("ttl1h"), true, true), 0).0;
    assert_eq!(effective_main(marked, &s), "5m");
}

fn base() -> Observed {
    Observed {
        wiring: Wiring::Decided(Some(MainCacheTtl::OneHour)),
        env: EnvTtl::default(),
        user: FileState::Absent,
        project: [FileState::Absent; 2],
        managed: false,
        dedicated: FileState::NoChoice,
        arguments: false,
    }
}

#[test]
fn decision_table_reasons_name_source_kinds_only() {
    assert_eq!(decide(&base()), (Reason::Inject, ChildEnv::Inject));
    let cases: Vec<(Observed, Reason)> = vec![
        (
            Observed {
                wiring: Wiring::Decided(None),
                ..base()
            },
            Reason::Decision(None),
        ),
        (
            Observed {
                wiring: Wiring::Decided(Some(MainCacheTtl::Default)),
                ..base()
            },
            Reason::Decision(Some(MainCacheTtl::Default)),
        ),
        (
            Observed {
                wiring: Wiring::Unavailable("x"),
                ..base()
            },
            Reason::Unavailable("x"),
        ),
        (
            Observed {
                env: EnvTtl {
                    force_5m: true,
                    ..EnvTtl::default()
                },
                ..base()
            },
            Reason::Environment,
        ),
        (
            Observed {
                arguments: true,
                ..base()
            },
            Reason::Arguments,
        ),
        (
            Observed {
                user: FileState::Choice,
                ..base()
            },
            Reason::UserSettings,
        ),
        (
            Observed {
                project: [FileState::NoChoice, FileState::Choice],
                ..base()
            },
            Reason::ProjectSettings,
        ),
        (
            Observed {
                dedicated: FileState::Choice,
                ..base()
            },
            Reason::DedicatedSettings,
        ),
        (
            Observed {
                managed: true,
                ..base()
            },
            Reason::ManagedSettings,
        ),
        (
            Observed {
                user: FileState::Unreadable,
                ..base()
            },
            Reason::Unreadable("사용자 설정"),
        ),
    ];
    for (observed, reason) in cases {
        assert_eq!(decide(&observed), (reason, ChildEnv::Keep), "{observed:?}");
        let text = reason.text();
        assert!(text.starts_with("넣지 않음"));
        assert!(!text.contains("5m"));
    }
    let secret = EnvTtl {
        ttl: Some("private-value".into()),
        ..EnvTtl::default()
    };
    let (reason, child) = decide(&Observed {
        env: secret,
        ..base()
    });
    assert_eq!(child, ChildEnv::Keep);
    assert!(!reason.text().contains("private-value"));
}

#[test]
fn child_env_operations_match_the_design() {
    assert_eq!(
        ChildEnv::Inject.set(),
        &[(TTL_VAR, "1h"), (MARKER_VAR, "launcher")]
    );
    assert!(ChildEnv::Inject.remove().is_empty());
    assert_eq!(ChildEnv::RemoveInherited.remove(), &[TTL_VAR, MARKER_VAR]);
    assert_eq!(ChildEnv::RemoveMarker.remove(), &[MARKER_VAR]);
    for op in [
        ChildEnv::RemoveInherited,
        ChildEnv::RemoveMarker,
        ChildEnv::Keep,
    ] {
        assert!(op.set().is_empty());
    }
    assert!(ChildEnv::Keep.remove().is_empty());
    for op in [
        ChildEnv::Inject,
        ChildEnv::RemoveInherited,
        ChildEnv::RemoveMarker,
        ChildEnv::Keep,
    ] {
        assert!(
            op.set()
                .iter()
                .all(|(n, _)| *n != ENABLE_1H_VAR && !n.contains("SUBAGENT"))
        );
    }
}

#[test]
fn settings_files_are_judged_by_key_presence_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    assert_eq!(settings_file(&path), FileState::Absent);
    let cases: [(&[u8], FileState); 9] = [
        (br#"{}"#, FileState::NoChoice),
        (br#"{"env":{"OTHER":"1"},"model":"x"}"#, FileState::NoChoice),
        (br#"{"promptCacheTtl":"5m"}"#, FileState::Choice),
        (
            br#"{"env":{"CLAUDE_CODE_PROMPT_CACHE_TTL":"1h"}}"#,
            FileState::Choice,
        ),
        (
            br#"{"env":{"FORCE_PROMPT_CACHING_5M":"1"}}"#,
            FileState::Choice,
        ),
        (
            br#"{"env":{"ENABLE_PROMPT_CACHING_1H":"1"}}"#,
            FileState::Choice,
        ),
        (br#"{"env":"x"}"#, FileState::Unreadable),
        (br#"[]"#, FileState::Unreadable),
        (b"{broken", FileState::Unreadable),
    ];
    for (bytes, state) in cases {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            settings_file(&path),
            state,
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
    std::fs::write(&path, vec![b' '; (SETTINGS_LIMIT + 1) as usize]).unwrap();
    assert_eq!(settings_file(&path), FileState::Unreadable);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(settings_file(&path), FileState::Unreadable);
}

#[test]
fn arguments_and_managed_sources_including_registry() {
    let os = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(arguments_choose(&os(&["-p", "--settings", "a.json"])));
    assert!(arguments_choose(&os(&["--settings=a.json"])));
    assert!(arguments_choose(&os(&["--setting-sources", "user"])));
    assert!(!arguments_choose(&os(&["--resume", "x", "--settingsx"])));
    let dir = tempfile::tempdir().unwrap();
    let sources = Sources {
        user_dir: dir.path().join("user"),
        profile_dir: Some(dir.path().join("profile")),
        working_dir: dir.path().join("work"),
        managed_dirs: vec![dir.path().join("managed")],
    };
    assert!(!sources.managed(&|| false));
    assert!(sources.managed(&|| true), "HKLM or HKCU Settings value");
    std::fs::create_dir_all(dir.path().join("managed/managed-settings.d")).unwrap();
    assert!(
        !sources.managed(&|| false),
        "an empty drop-in folder is no source"
    );
    std::fs::write(dir.path().join("managed/managed-settings.d/a.json"), b"{}").unwrap();
    assert!(sources.managed(&|| false));
    std::fs::remove_dir_all(dir.path().join("managed")).unwrap();
    std::fs::create_dir_all(dir.path().join("profile")).unwrap();
    std::fs::write(dir.path().join("profile/remote-settings.json"), b"{}").unwrap();
    assert!(
        sources.managed(&|| false),
        "remote cache under the moved-from profile"
    );
    let observed = sources.observe(
        Wiring::Decided(Some(MainCacheTtl::OneHour)),
        EnvTtl::default(),
        None,
        &[],
        &|| false,
    );
    assert_eq!(decide(&observed).0, Reason::ManagedSettings);
}
