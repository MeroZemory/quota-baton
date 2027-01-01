use super::*;

async fn pause(h: &Harness, id: &str) {
    h.state
        .accounts
        .change(id, Some(UserState::Paused), None, None, None)
        .await
        .unwrap();
}

/// D30 amendment 1: a full socket pool does not make an unmarked account
/// ineligible, so a stopped session goes there over HTTP instead of landing on
/// the marked account.
#[tokio::test]
async fn n10_full_unmarked_account_keeps_a_stopped_session_off_the_marked_one() {
    let h = Harness::new_with_options(3, false, false, None, Some((30, 2))).await;
    h.fake.state.keep_old_connections();
    let [source, clean, marked] = [0, 1, 2].map(|i| h.ids[i].clone());
    let session = "synthetic-n10-outside-full";
    h.pins.set(Provider::Codex, None, source.clone());
    let (mut socket, _) = connect_async(session_request(&h, session)).await.unwrap();
    socket.close(None).await.unwrap();
    drop(socket);
    capacity_count(&h, &source, 0).await;
    let mut occupied = learn_one_socket_cap(&h, &clean, "synthetic-n10-occupied").await;
    h.state.bindings.set_outside_use_for_test(&marked, true);
    pause(&h, &source).await;
    let dials = h.fake.state.requests().len();
    let Error::Http(response) = connect_async(session_request(&h, session))
        .await
        .expect_err("the eligible unmarked account is reachable over HTTP")
    else {
        panic!("capacity HTTP fallback expected")
    };
    assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
    assert_eq!(h.fake.state.requests().len(), dials);
    assert_eq!(h.state.ws_reserved_for_test(&marked), 0);
    // Without another eligible account the marked one is the last resort.
    pause(&h, &clean).await;
    let (mut moved, response) = connect_async(session_request(&h, session)).await.unwrap();
    assert_eq!(response.headers()["x-quota-baton-account"], marked.as_str());
    moved.close(None).await.unwrap();
    occupied.close(None).await.unwrap();
}
