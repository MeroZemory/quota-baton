pub(super) fn status_without_platform_trailer(status: &str) -> &str {
    status
}

pub(super) fn configure_test_registry(_command: &mut std::process::Command) -> std::io::Result<()> {
    Ok(())
}

/// Unix has no login autostart values to protect; the snapshot is empty.
pub(super) struct RunSnapshot;

pub(super) fn real_run_snapshot() -> std::io::Result<RunSnapshot> {
    Ok(RunSnapshot)
}

pub(super) fn verify_real_run_unchanged(_before: &RunSnapshot) -> std::io::Result<()> {
    Ok(())
}
