use super::*;

#[tokio::test]
async fn cancellation_while_joining_retained_write_restores_admission() {
    let credits = ResetCredits::default();
    let retained = credits.admit().unwrap();
    let mut preparation = Box::pin(credits.prepare_takeover());
    tokio::select! {
        biased;
        _ = &mut preparation => panic!("retained write was not joined"),
        _ = async {} => {},
    }
    assert!(credits.admit().is_err());
    drop(preparation);
    assert!(credits.admit().is_ok());
    drop(retained);
    let guard = credits.prepare_takeover().await;
    assert!(credits.admit().is_err());
    drop(guard);
    assert!(credits.admit().is_ok());
}

#[tokio::test]
async fn overlapping_preparations_do_not_reopen_or_undo_commit() {
    let credits = ResetCredits::default();
    let first = credits.prepare_takeover().await;
    let mut second = Box::pin(credits.prepare_takeover());
    tokio::select! {
        biased;
        _ = &mut second => panic!("exclusive preparation overlapped"),
        _ = async {} => {},
    }
    drop(first);
    assert!(credits.admit().is_err());
    let second = second.await;
    second.commit();
    assert!(credits.admit().is_err());
    drop(credits.prepare_takeover().await);
    assert!(credits.admit().is_err());
}

#[tokio::test]
async fn preparation_drop_does_not_undo_permanent_close() {
    let credits = ResetCredits::default();
    let guard = credits.prepare_takeover().await;
    let mut closing = Box::pin(credits.close());
    tokio::select! {
        biased;
        _ = &mut closing => panic!("close bypassed preparation"),
        _ = async {} => {},
    }
    drop(guard);
    closing.await;
    assert!(credits.admit().is_err());
}
