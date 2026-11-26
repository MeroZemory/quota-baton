use super::takeover_preparation::TakeoverRefreshGuard;
use super::*;
#[tokio::test]
async fn takeover_pauses_overlap_without_stopping_scheduler() {
    let lifecycle = Arc::new(RefreshLifecycle::default());
    let first = TakeoverRefreshGuard::new(lifecycle.clone());
    let second = TakeoverRefreshGuard::new(lifecycle.clone());
    assert!(lifecycle.admit().is_none());
    tokio::select! {
        biased;
        _ = lifecycle.wait(false) => panic!("pause stopped scheduler"),
        _ = async {} => {},
    }
    drop(first);
    assert!(lifecycle.admit().is_none());
    drop(second);
    assert!(lifecycle.admit().is_some());
}

#[tokio::test]
async fn takeover_commit_survives_another_pause_drop_and_wakes_scheduler() {
    let lifecycle = Arc::new(RefreshLifecycle::default());
    let first = TakeoverRefreshGuard::new(lifecycle.clone());
    let second = TakeoverRefreshGuard::new(lifecycle.clone());
    let mut stopped = Box::pin(lifecycle.wait(false));
    tokio::select! {
        biased;
        _ = &mut stopped => panic!("pause stopped scheduler"),
        _ = async {} => {},
    }
    first.commit();
    drop(second);
    tokio::time::timeout(Duration::from_secs(1), stopped)
        .await
        .unwrap();
    assert!(lifecycle.admit().is_none());
}

#[tokio::test]
async fn cancelled_takeover_pause_restores_admission_but_retains_active_work() {
    let lifecycle = Arc::new(RefreshLifecycle::default());
    let active = lifecycle.admit().unwrap();
    let mut preparation = Box::pin(async {
        let guard = TakeoverRefreshGuard::new(lifecycle.clone());
        lifecycle.wait(true).await;
        guard
    });
    tokio::select! {
        biased;
        _ = &mut preparation => panic!("preparation did not join active work"),
        _ = async {} => {},
    }
    assert!(lifecycle.admit().is_none());
    drop(preparation);
    assert!(lifecycle.admit().is_some());
    assert_eq!(lifecycle.state.lock().unwrap().active, 1);
    drop(active);
    lifecycle.wait(true).await;
}
