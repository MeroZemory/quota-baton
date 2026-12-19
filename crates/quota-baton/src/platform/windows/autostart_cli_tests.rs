use super::*;
use clap::Parser;

#[test]
fn r17_wire_cli_defaults_to_login_start_and_accepts_legacy_opt_in() {
    for flags in [vec![], vec!["--autostart"]] {
        let cli =
            crate::Cli::try_parse_from(["quota-baton", "wire"].into_iter().chain(flags)).unwrap();
        let crate::Command::Platform(PlatformCommand::Wire { no_autostart, .. }) = cli.command
        else {
            panic!("expected Windows wire command");
        };
        assert!(!no_autostart);
    }
    let cli = crate::Cli::try_parse_from(["quota-baton", "wire", "--no-autostart"]).unwrap();
    let crate::Command::Platform(PlatformCommand::Wire { no_autostart, .. }) = cli.command else {
        panic!("expected Windows wire command");
    };
    assert!(no_autostart);
    assert!(
        crate::Cli::try_parse_from(["quota-baton", "wire", "--autostart", "--no-autostart"])
            .is_err()
    );
    assert!(cutover::WireOptions::default().autostart);
}

#[test]
fn cache_only_requires_ttl_and_excludes_other_wire_changes() {
    let args = ["quota-baton", "wire", "--cache-only"];
    assert!(crate::Cli::try_parse_from(args).is_err());
    let parse = |extra: &[&str]| {
        crate::Cli::try_parse_from(
            args.into_iter()
                .chain(["--claude-main-cache-ttl", "default"])
                .chain(extra.iter().copied()),
        )
    };
    assert!(parse(&[]).is_ok());
    assert!(parse(&["--apply"]).is_ok());
    for flag in [
        "--force",
        "--autostart",
        "--no-autostart",
        "--disable-cpa-tasks",
        "--detach-chatgpt-session-homes",
        "--codex-mode=none",
        "--claude-mode=dedicated",
    ] {
        assert!(parse(&[flag]).is_err(), "{flag}");
    }
}
