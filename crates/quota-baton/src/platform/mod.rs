//! The only OS selection boundary for the CLI.
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod native;
#[cfg(unix)]
#[path = "unix/mod.rs"]
mod native;
pub(crate) use native::*;

pub(crate) fn configure_runtime(command: &crate::Command, builder: &mut tokio::runtime::Builder) {
    // One Windows launcher stays with each native client. Keep asynchronous
    // progress during blocking child waits, without a CPU-sized pool per client.
    // An explicit operator override still belongs to Tokio and its children.
    #[cfg(windows)]
    if matches!(
        command,
        crate::Command::Platform(PlatformCommand::LaunchClient { .. })
    ) && std::env::var_os("TOKIO_WORKER_THREADS").is_none()
    {
        builder.worker_threads(2);
    }
    #[cfg(unix)]
    let _ = (command, builder);
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn only_launchers_use_a_small_default_pool() {
        let workers = |args: &[&str]| {
            let cli = crate::Cli::try_parse_from(args).unwrap();
            let mut builder = tokio::runtime::Builder::new_multi_thread();
            builder.worker_threads(3);
            configure_runtime(&cli.command, &mut builder);
            builder.build().unwrap().metrics().num_workers()
        };
        assert_eq!(workers(&["qb", "serve"]), 3);
        assert_eq!(workers(&["qb", "doctor"]), 3);
        let expected = if std::env::var_os("TOKIO_WORKER_THREADS").is_some() {
            3
        } else {
            2
        };
        for client in ["codex", "claude"] {
            assert_eq!(
                workers(&[
                    "qb",
                    "launch-client",
                    "--client",
                    client,
                    "--command",
                    "stub",
                    "--",
                    "serve"
                ]),
                expected
            );
        }
    }
}
