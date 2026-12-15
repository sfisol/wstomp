//! The reconnect loop, against an address where nothing listens, or a bare
//! WebSocket server that never answers in STOMP.

mod common;

use std::{
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use tokio::{
    net::TcpListener,
    sync::mpsc::{self, UnboundedReceiver},
    time::timeout,
};
use wstomp::{ReconnectControl, WStompConfig, WStompConnectError, WStompReconnectHandle};

use common::{EVENT_TIMEOUT, accept, read_stomp};

/// Nothing listens on port 1, so an attempt to connect there fails at once.
const NOWHERE: &str = "ws://127.0.0.1:1/";

/// A call of the reconnect callback: when it came, and whether it was given
/// a connection or an error.
#[derive(Debug)]
struct Attempt {
    at: Instant,
    result: Result<(), WStompConnectError>,
}

/// Starts the reconnect loop of `config`, with a callback that reports every
/// call on the returned channel and answers the `n`th, counted from 0, with
/// `answer(n)`. A connection it is given it first reads to the end, as an app
/// would.
fn start(
    config: WStompConfig<String>,
    answer: impl Fn(usize) -> ReconnectControl + 'static,
) -> (WStompReconnectHandle, UnboundedReceiver<Attempt>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let calls = Cell::new(0);

    let handle = config
        .on_reconnect(move |result| {
            let at = Instant::now();
            let n = calls.replace(calls.get() + 1);
            let (client, result) = match result {
                Ok(client) => (Some(client), Ok(())),
                Err(err) => (None, Err(err)),
            };
            let _ = tx.send(Attempt { at, result });
            let control = answer(n);
            async move {
                if let Some(mut client) = client {
                    while client.recv().await.is_some() {}
                }
                control
            }
        })
        .build_and_connect()
        .unwrap();

    (handle, rx)
}

/// The next call of the callback, or `None` once the loop is over and has
/// dropped its callback.
async fn next(attempts: &mut UnboundedReceiver<Attempt>) -> Option<Attempt> {
    timeout(EVENT_TIMEOUT, attempts.recv())
        .await
        .expect("no attempt before the timeout")
}

#[actix_rt::test]
async fn the_reconnect_loop_gives_up_at_its_time_limit() {
    // The attempt fails at once, and by then the time limit of zero is up.
    let config = WStompConfig::new(NOWHERE.to_owned()).retry_max_elapsed_time(0);
    let (_handle, mut attempts) = start(config, |_| ReconnectControl::Continue);

    let failed = next(&mut attempts)
        .await
        .expect("the loop ended at once")
        .result;
    assert!(
        matches!(failed, Err(WStompConnectError::WsClientError(_))),
        "{failed:?}"
    );
    let limit = next(&mut attempts)
        .await
        .expect("the loop ended without a word")
        .result;
    assert!(
        matches!(limit, Err(WStompConnectError::ReconnectionLimit)),
        "{limit:?}"
    );
    // The loop is over, and has dropped its callback.
    assert!(next(&mut attempts).await.is_none());
}

#[actix_rt::test]
async fn a_session_that_ends_is_followed_by_a_new_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());

    // No session is too short to count as one that worked, so the next
    // attempt comes at once.
    let config = WStompConfig::new(url).retry_initial_interval(0);
    let (_handle, mut attempts) = start(config, |_| ReconnectControl::Continue);

    for _ in 0..2 {
        let server = timeout(EVENT_TIMEOUT, accept(&listener))
            .await
            .expect("no connection before the timeout");
        let attempt = next(&mut attempts).await.expect("the loop ended");
        assert!(attempt.result.is_ok(), "{:?}", attempt.result);
        // Ends the session: the callback reads the client to the end, and
        // returns.
        drop(server);
    }
}

#[actix_rt::test]
async fn every_attempt_asks_for_a_fresh_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());

    let issued = AtomicUsize::new(0);
    let config = WStompConfig::new(url)
        .retry_initial_interval(0)
        .auth_token_fn(move || {
            let n = issued.fetch_add(1, Ordering::Relaxed) + 1;
            async move { Some(format!("token-{n}")) }
        });
    let (_handle, _attempts) = start(config, |_| ReconnectControl::Continue);

    for n in 1..=2 {
        let mut server = timeout(EVENT_TIMEOUT, accept(&listener))
            .await
            .expect("no connection before the timeout");
        let connect = String::from_utf8(read_stomp(&mut server).await).unwrap();
        assert!(
            connect.contains(&format!("\nAuthorization:token-{n}\n")),
            "{connect:?}"
        );
        drop(server);
    }
}

#[actix_rt::test]
async fn stop_ends_the_loop() {
    let config = WStompConfig::new(NOWHERE.to_owned());
    let (handle, mut attempts) = start(config, |_| ReconnectControl::Stop);

    next(&mut attempts).await.expect("the loop ended at once");
    // The loop is over, and has dropped its callback.
    assert!(next(&mut attempts).await.is_none());
    assert!(handle.is_finished());
}

#[actix_rt::test]
async fn abort_ends_the_loop() {
    // The default backoff waits 1.5 to 4.5 s, so no second attempt comes
    // before the abort.
    let config = WStompConfig::new(NOWHERE.to_owned());
    let (handle, mut attempts) = start(config, |_| ReconnectControl::Continue);

    next(&mut attempts).await.expect("the loop ended at once");
    handle.abort();
    assert!(next(&mut attempts).await.is_none());
    assert!(handle.is_finished());
}

#[actix_rt::test]
async fn dropping_the_handle_ends_the_loop() {
    let config = WStompConfig::new(NOWHERE.to_owned());
    let (handle, mut attempts) = start(config, |_| ReconnectControl::Continue);

    next(&mut attempts).await.expect("the loop ended at once");
    drop(handle);
    assert!(next(&mut attempts).await.is_none());
}

#[actix_rt::test]
async fn delay_then_waits_as_told_and_starts_the_backoff_over() {
    use ReconnectControl::{Continue, DelayThen, Stop};

    // Waits of 0.5 to 1.5 s at first, but of 5 to 15 s after a failure.
    let config = WStompConfig::new(NOWHERE.to_owned())
        .retry_initial_interval(1)
        .retry_multiplier(10.0);
    let delay = Duration::from_millis(300);
    let answers = [Continue, DelayThen(delay), Continue, Stop];
    let (_handle, mut attempts) = start(config, move |n| answers[n].clone());

    // Were the backoff not started over, the last attempt would come after
    // the timeout.
    let mut at = Vec::new();
    while let Some(attempt) = next(&mut attempts).await {
        at.push(attempt.at);
    }
    assert_eq!(at.len(), 4, "{at:?}");

    // The delay, instead of the backoff.
    let delayed = at[2] - at[1];
    assert!(
        delay <= delayed && delayed < Duration::from_secs(1),
        "{delayed:?}"
    );
    // The backoff from the start, of 0.5 to 1.5 s.
    let waited = at[3] - at[2];
    assert!(waited < Duration::from_secs(2), "{waited:?}");
}
