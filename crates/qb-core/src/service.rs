//! Headless service lifecycle; native operations live behind one platform boundary.
use crate::{config::Config, relay::RelayState};
use std::{future::Future, path::Path, sync::Arc};

pub fn trace_handover_phase(phase: &'static str) {
    tracing::info!(pid = std::process::id(), phase, "Core handover lifecycle");
}

pub(crate) async fn wait_handover_ready() -> bool {
    crate::platform::service::wait_handover_ready().await
}

pub async fn prepare_listener_shutdown(relay: Arc<RelayState>) {
    crate::platform::service::prepare_listener_shutdown(relay).await;
}

pub fn prepare_process() -> anyhow::Result<()> {
    crate::platform::service::prepare_process()
}
/// `legacy_incumbent_verified` lets Windows take over an incumbent that predates
/// the authenticated preflight (404). The caller must have verified that
/// incumbent's observability worker externally; Unhealthy is still refused.
pub async fn handle_takeover(
    home: &Path,
    config: &Config,
    takeover: bool,
    legacy_incumbent_verified: bool,
) -> anyhow::Result<bool> {
    crate::platform::service::handle_takeover(home, config, takeover, legacy_incumbent_verified)
        .await
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncumbentWorker {
    Offline,
    Ready,
    Unhealthy,
    Unsupported,
}

pub const OBSERVABILITY_WORKER_HEADER: &str = "x-qb-observability-worker";

pub(crate) fn observability_worker_header(relay: &RelayState) -> Option<&'static str> {
    crate::platform::service::observability_worker_header(relay)
}

pub async fn inspect_incumbent(
    home: &Path,
    config: &Config,
) -> anyhow::Result<Option<IncumbentWorker>> {
    crate::platform::service::inspect_incumbent(home, config).await
}

pub fn drain_recipient() -> Option<u32> {
    crate::platform::service::drain_recipient()
}

pub(crate) enum DrainError {
    Refused,
    LeaseTimeout,
}

pub(crate) async fn wait_for_drain_lease(relay: &RelayState) -> Result<(), DrainError> {
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        relay.wait_for_lease_release(),
    )
    .await
    .map_err(|_| DrainError::LeaseTimeout)
}

pub(crate) async fn start_admin_drain(
    relay: &Arc<RelayState>,
    recipient: Option<u32>,
    timeout: u64,
    managed: bool,
) -> Result<axum::response::Response, DrainError> {
    crate::platform::service::start_admin_drain(relay, recipient, timeout, managed).await
}

pub fn initialize_listeners(config: &Config) -> anyhow::Result<()> {
    crate::platform::service::initialize_listeners(config)
}

/// Native peer authorization determines whether a CLI may prefer the admin socket.
pub fn admin_socket_path_if_allowed() -> Option<std::path::PathBuf> {
    crate::platform::admin_socket_path_if_allowed()
}
pub fn routes(relay: Arc<RelayState>) -> axum::Router {
    crate::platform::service::routes(relay)
}
pub fn notify_ready() -> anyhow::Result<()> {
    crate::platform::service::notify_ready()
}
pub async fn wait_for_shutdown(relay: Arc<RelayState>) -> anyhow::Result<()> {
    crate::platform::service::wait_for_shutdown(relay).await
}
pub fn should_release_lease_early() -> bool {
    crate::platform::service::should_release_lease_early()
}
pub async fn complete_shutdown<F: Future<Output = anyhow::Result<()>>>(
    work: F,
) -> anyhow::Result<()> {
    crate::platform::service::complete_shutdown(work).await
}
pub fn finish() -> anyhow::Result<()> {
    crate::platform::service::finish()
}

pub fn validate_listener_drain(clean: bool) -> anyhow::Result<()> {
    crate::platform::service::validate_listener_drain(clean)
}

pub fn retry_durable_cleanup() -> bool {
    crate::platform::service::retry_durable_cleanup()
}

pub fn defer_error_exit(code: i32) {
    crate::platform::service::defer_error_exit(code)
}
pub fn finish_process() -> anyhow::Result<()> {
    crate::platform::service::finish_process()
}
pub fn retain_observability(obs: Arc<crate::observability::Observability>) -> anyhow::Result<()> {
    crate::platform::service::retain_observability(obs)
}
pub fn retain_store_lease(store: &crate::accounts::AccountStore) -> anyhow::Result<()> {
    store.retain_service_lease()
}

pub async fn drain_connections<F: Future<Output = bool>>(
    work: F,
    limit: std::time::Duration,
) -> bool {
    crate::platform::service::drain_connections(work, limit).await
}
pub fn defer_startup_error(result: anyhow::Result<()>) -> anyhow::Result<Option<anyhow::Error>> {
    crate::platform::service::defer_startup_error(result)
}

pub fn shutdown_retry_notice() {
    tracing::warn!("Waiting for durable service shutdown storage");
}

mod box_service;
pub use box_service::{BoxService, BoxServiceOwner};
