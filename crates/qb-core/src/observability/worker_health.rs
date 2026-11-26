//! Queue-independent lifecycle supervision. No request data or panic payloads enter status.
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::{
    cell::Cell,
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerState {
    Running,
    Stopped,
    Failed,
    Panicked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerOperation {
    Starting,
    Waiting,
    Reconcile,
    Flush,
    Freeze,
    Resume,
    Event,
    Maintenance,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerFailure {
    UnexpectedExit,
    QueueDisconnected,
    ShutdownFlush,
    Panic,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct WorkerStatus {
    pub(crate) pid: u32,
    pub(crate) state: WorkerState,
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) stopped_at: Option<DateTime<Utc>>,
    pub(crate) operation: WorkerOperation,
    pub(crate) failure: Option<WorkerFailure>,
    // Static compile-time source location, bounded and filtered before serialization.
    pub(crate) panic_file: Option<String>,
    pub(crate) panic_line: Option<u32>,
    pub(crate) panic_column: Option<u32>,
}

pub(super) struct Health {
    status: Mutex<WorkerStatus>,
    stopping: AtomicBool,
}

type SourceLocation = (String, u32, u32);
thread_local! {
    static SUPERVISED: Cell<bool> = const { Cell::new(false) };
    static PANIC_LOCATION: Cell<Option<SourceLocation>> = const { Cell::new(None) };
}

fn install_hook() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if SUPERVISED.with(Cell::get) {
                // The ordinary hook prints arbitrary payloads. Suppress it only on
                // this worker; every other thread retains the previous hook.
                PANIC_LOCATION.with(|slot| {
                    slot.set(info.location().map(|location| {
                        let file = location
                            .file()
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or_default();
                        let file = file
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                            .take(160)
                            .collect();
                        (file, location.line(), location.column())
                    }));
                });
            } else {
                previous(info);
            }
        }));
    });
}

impl Health {
    pub(super) fn new() -> Self {
        install_hook();
        Self {
            status: Mutex::new(WorkerStatus {
                pid: std::process::id(),
                state: WorkerState::Running,
                started_at: Utc::now(),
                stopped_at: None,
                operation: WorkerOperation::Starting,
                failure: None,
                panic_file: None,
                panic_line: None,
                panic_column: None,
            }),
            stopping: AtomicBool::new(false),
        }
    }

    pub(super) fn status(&self) -> WorkerStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(super) fn operation(&self, operation: WorkerOperation) {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .operation = operation;
    }

    pub(super) fn stop_requested(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(super) fn request_stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    pub(super) fn supervise(&self, home: &Path, work: impl FnOnce() -> Result<(), WorkerFailure>) {
        PANIC_LOCATION.with(|slot| slot.set(None));
        SUPERVISED.with(|slot| slot.set(true));
        let result = panic::catch_unwind(AssertUnwindSafe(work));
        SUPERVISED.with(|slot| slot.set(false));
        let (state, failure) = match result {
            Ok(Ok(())) if self.stop_requested() => (WorkerState::Stopped, None),
            Ok(Ok(())) => (WorkerState::Failed, Some(WorkerFailure::UnexpectedExit)),
            Ok(Err(reason)) => (WorkerState::Failed, Some(reason)),
            Err(payload) => {
                // Even a custom payload's destructor can panic or disclose data.
                // One leaked payload on terminal worker failure is bounded per worker.
                std::mem::forget(payload);
                (WorkerState::Panicked, Some(WorkerFailure::Panic))
            }
        };
        let status = {
            let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
            status.state = state;
            status.failure = failure;
            status.stopped_at = Some(Utc::now());
            if let Some((file, line, column)) = PANIC_LOCATION.with(|slot| slot.take()) {
                status.panic_file = Some(file);
                status.panic_line = Some(line);
                status.panic_column = Some(column);
            }
            status.clone()
        };
        if failure.is_some() {
            // A single replaced record, under 1 KiB. No queue, unbounded log, or
            // request-dependent strings. Status remains available if storage fails.
            let written = serde_json::to_vec(&status)
                .ok()
                .filter(|b| b.len() <= 1024)
                .is_some_and(|bytes| {
                    super::atomic_write(&home.join("state/observability-worker.json"), &bytes)
                        .is_ok()
                });
            tracing::error!(
                code = "observability_worker_terminated",
                ?state,
                ?failure,
                operation = ?status.operation,
                stopped_at = ?status.stopped_at,
                diagnostic_written = written,
                "Observability worker terminated unexpectedly"
            );
        }
    }
}
