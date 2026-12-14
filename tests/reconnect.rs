//! The reconnect loop, against an address where nothing listens.

use std::time::Duration;

use tokio::{sync::mpsc, time::timeout};
use wstomp::{ReconnectControl, WStompConfig, WStompConnectError};

#[actix_rt::test]
async fn the_reconnect_loop_gives_up_at_its_time_limit() {
    let (tx, mut rx) = mpsc::unbounded_channel();

    // Nothing listens on port 1, so the attempt fails at once, and by then
    // the time limit of zero is up.
    let _handle = WStompConfig::new("ws://127.0.0.1:1/".to_owned())
        .retry_max_elapsed_time(0)
        .on_reconnect(move |result| {
            let _ = tx.send(result.err());
            async { ReconnectControl::Continue }
        })
        .build_and_connect()
        .unwrap();

    let mut next = async || {
        timeout(Duration::from_secs(4), rx.recv())
            .await
            .expect("no attempt before the timeout")
    };
    let failed = next().await.expect("the loop ended at once");
    assert!(
        matches!(failed, Some(WStompConnectError::WsClientError(_))),
        "{failed:?}"
    );
    let limit = next().await.expect("the loop ended without a word");
    assert!(
        matches!(limit, Some(WStompConnectError::ReconnectionLimit)),
        "{limit:?}"
    );
    // The loop is over, and has dropped its callback.
    assert!(next().await.is_none());
}
