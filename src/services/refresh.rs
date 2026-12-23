//! Single-flight background runner for full scans.
//!
//! A full scan runs in its own tokio task, so it keeps going when the HTTP
//! client that asked for it disconnects. Only one full scan runs at a time;
//! a second start while one is running returns the current status.

use serde::Serialize;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Progress of the latest full scan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RefreshStatus {
    pub running: bool,
    pub scanned: usize,
    pub total: usize,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

/// Shared handle to a [`RefreshStatus`]. Cloning shares the same status.
#[derive(Debug, Clone, Default)]
pub struct RefreshState {
    inner: Arc<Mutex<RefreshStatus>>,
}

impl RefreshState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The process-wide state used by the API and the scheduler.
    pub fn global() -> &'static RefreshState {
        static GLOBAL: OnceLock<RefreshState> = OnceLock::new();
        GLOBAL.get_or_init(RefreshState::new)
    }

    fn lock(&self) -> MutexGuard<'_, RefreshStatus> {
        // A panic never happens while the lock is held, but recover anyway so
        // the status can always be reset.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> RefreshStatus {
        self.lock().clone()
    }

    pub fn set_total(&self, n: usize) {
        self.lock().total = n;
    }

    pub fn inc_scanned(&self) {
        self.lock().scanned += 1;
    }

    fn finish(&self, error: Option<String>) {
        let mut status = self.lock();
        status.running = false;
        status.finished_at = Some(chrono::Utc::now().to_rfc3339());
        status.error = error;
    }
}

/// Resets `running` when the spawned task ends, also on panic.
struct FinishGuard {
    state: RefreshState,
    error: Option<String>,
    completed: bool,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let error = if self.completed {
            self.error.take()
        } else {
            Some("full scan panicked".to_string())
        };
        self.state.finish(error);
    }
}

/// Starts `work` in a background task unless a full scan is already running.
///
/// Returns `(true, status)` when a new scan was started, or `(false, status)`
/// with the running scan's status when one was already in progress.
pub fn start_full_scan<F, Fut>(state: &RefreshState, work: F) -> (bool, RefreshStatus)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let snapshot = {
        let mut status = state.lock();
        if status.running {
            return (false, status.clone());
        }
        *status = RefreshStatus {
            running: true,
            started_at: Some(chrono::Utc::now().to_rfc3339()),
            ..RefreshStatus::default()
        };
        status.clone()
    };

    let state = state.clone();
    tokio::spawn(async move {
        let mut guard = FinishGuard {
            state,
            error: None,
            completed: false,
        };
        let result = work().await;
        if let Err(e) = result {
            log::error!("Full scan failed: {e:#}");
            guard.error = Some(format!("{e:#}"));
        }
        guard.completed = true;
    });

    (true, snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::oneshot;

    async fn wait_until_done(state: &RefreshState) -> RefreshStatus {
        for _ in 0..200 {
            let status = state.status();
            if !status.running {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("full scan did not finish");
    }

    #[tokio::test]
    async fn refresh_work_finishes_after_caller_is_dropped() {
        let state = RefreshState::new();
        let done = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = oneshot::channel::<()>();

        let caller = {
            let state = state.clone();
            let done = done.clone();
            tokio::spawn(async move {
                start_full_scan(&state, move || async move {
                    let _ = release_rx.await;
                    done.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                });
                // Stand-in for a request that waits until the client goes away.
                std::future::pending::<()>().await;
            })
        };
        while !state.status().running {
            tokio::task::yield_now().await;
        }
        caller.abort();
        let _ = caller.await;

        release_tx.send(()).unwrap();
        let status = wait_until_done(&state).await;
        assert_eq!(done.load(Ordering::SeqCst), 1);
        assert!(status.finished_at.is_some());
        assert_eq!(status.error, None);
    }

    #[tokio::test]
    async fn refresh_second_start_while_running_is_ignored() {
        let state = RefreshState::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = oneshot::channel::<()>();

        let first_runs = runs.clone();
        let (started, status) = start_full_scan(&state, move || async move {
            first_runs.fetch_add(1, Ordering::SeqCst);
            let _ = release_rx.await;
            Ok(())
        });
        assert!(started);
        assert!(status.running);

        let second_runs = runs.clone();
        let (started, status) = start_full_scan(&state, move || async move {
            second_runs.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(!started);
        assert!(status.running);

        release_tx.send(()).unwrap();
        wait_until_done(&state).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refresh_error_is_recorded_and_running_reset() {
        let state = RefreshState::new();
        start_full_scan(&state, || async {
            Err(anyhow::anyhow!("fake registry down"))
        });
        let status = wait_until_done(&state).await;
        assert!(!status.running);
        assert!(status.finished_at.is_some());
        assert_eq!(status.error.as_deref(), Some("fake registry down"));

        // A new start clears the old error.
        let (started, status) = start_full_scan(&state, || async { Ok(()) });
        assert!(started);
        assert_eq!(status.error, None);
        assert_eq!(wait_until_done(&state).await.error, None);
    }

    #[tokio::test]
    async fn refresh_panic_resets_running() {
        let state = RefreshState::new();
        start_full_scan(&state, || async { panic!("fake scan panic") });
        let status = wait_until_done(&state).await;
        assert!(!status.running);
        assert!(status.finished_at.is_some());
        assert_eq!(status.error.as_deref(), Some("full scan panicked"));

        let (started, _) = start_full_scan(&state, || async { Ok(()) });
        assert!(started);
    }

    #[tokio::test]
    async fn refresh_progress_updates_scanned_and_total() {
        let state = RefreshState::new();
        state.set_total(9);
        state.inc_scanned();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let (step_tx, step_rx) = oneshot::channel::<()>();

        let work_state = state.clone();
        let (started, status) = start_full_scan(&state, move || async move {
            work_state.set_total(3);
            work_state.inc_scanned();
            work_state.inc_scanned();
            let _ = step_tx.send(());
            let _ = release_rx.await;
            work_state.inc_scanned();
            Ok(())
        });
        assert!(started);
        assert_eq!((status.scanned, status.total), (0, 0));

        step_rx.await.unwrap();
        let status = state.status();
        assert!(status.running);
        assert_eq!((status.scanned, status.total), (2, 3));

        release_tx.send(()).unwrap();
        let status = wait_until_done(&state).await;
        assert_eq!((status.scanned, status.total), (3, 3));
    }

    #[test]
    fn refresh_status_serialises_expected_fields() {
        let json = serde_json::to_value(RefreshStatus::default()).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "error",
                "finished_at",
                "running",
                "scanned",
                "started_at",
                "total"
            ]
        );
    }
}
