//! The handler task against a bare WebSocket server, which completes the
//! handshake and then misbehaves in one particular way.

use std::time::Duration;

use awc::error::WsProtocolError;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Instant, timeout, timeout_at},
};
use wstomp::{
    WStompClient, WStompConfig, WStompConnectError, WStompError, WStompEvent,
    stomp::{FromServer, Message, ToServer, client::Connector},
};

/// Well below the 20 s ping interval, so an event within it comes from the
/// handler noticing the socket, not from a ping check.
const EVENT_TIMEOUT: Duration = Duration::from_secs(4);

/// Over the 64 KiB frame size limit `awc` has by default.
const OVERSIZED: usize = 70_000;

/// Connects a client to a fresh server and returns both ends.
async fn connect() -> (WStompClient, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());

    let (server, client) = tokio::join!(accept(&listener), awc::Client::new().ws(url).connect());
    let (_response, framed) = client.unwrap();

    (WStompClient::from_framed(framed), server)
}

/// Connects a client built from a config, as `configure` sets it up, to a
/// fresh server and returns both ends. The server never reads the CONNECT
/// frame the client sends.
async fn connect_with(
    configure: impl FnOnce(WStompConfig<String>) -> WStompConfig<String>,
) -> (WStompClient, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());

    let config = configure(WStompConfig::new(url));
    let (server, client) = tokio::join!(accept(&listener), config.build_and_connect());

    (client.unwrap(), server)
}

/// Completes the server side of the WebSocket handshake.
async fn accept(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();

    let mut request = Vec::new();
    let mut buf = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        let read = stream.read(&mut buf).await.unwrap();
        assert!(read > 0, "client closed during the handshake");
        request.extend_from_slice(&buf[..read]);
    }

    let request = String::from_utf8(request).unwrap();
    let key = request
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("sec-websocket-key")
                .then(|| value.trim().to_owned())
        })
        .unwrap();
    let accept = actix_http::ws::hash_key(key.as_bytes());

    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        std::str::from_utf8(&accept).unwrap()
    );
    stream.write_all(response.as_bytes()).await.unwrap();

    stream
}

/// A WebSocket frame from the server (so unmasked). `head` is its first byte:
/// the FIN bit and the opcode, e.g. 0x82 for a whole binary message.
fn frame(head: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![head];
    match payload.len() {
        len @ 0..=125 => frame.push(len as u8),
        len @ 126..=0xFFFF => {
            frame.push(126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        }
        len => {
            frame.push(127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(payload);
    frame
}

/// A STOMP RECEIPT frame in a whole binary message.
fn receipt(id: usize) -> Vec<u8> {
    frame(0x82, format!("RECEIPT\nreceipt-id:{id}\n\n\0").as_bytes())
}

fn assert_receipt(event: &WStompEvent, id: usize) {
    match event {
        WStompEvent::Message(message) => match &message.content {
            FromServer::Receipt { receipt_id } => assert_eq!(receipt_id, &id.to_string()),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn assert_overflow(event: &WStompEvent) {
    match event {
        WStompEvent::Error(err @ WStompError::WsReceive(WsProtocolError::Overflow)) => {
            assert!(!err.is_fatal(), "{err}")
        }
        other => panic!("{other:?}"),
    }
}

/// Reads the next frame from the client (so masked): its first byte, with
/// the FIN bit and the opcode, and its unmasked payload.
async fn read_frame(server: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 2];
    server.read_exact(&mut head).await?;
    let len = match head[1] & 0x7F {
        126 => {
            let mut len = [0; 2];
            server.read_exact(&mut len).await?;
            usize::from(u16::from_be_bytes(len))
        }
        127 => {
            let mut len = [0; 8];
            server.read_exact(&mut len).await?;
            usize::try_from(u64::from_be_bytes(len)).unwrap()
        }
        len => usize::from(len),
    };
    let mut mask = [0; 4];
    server.read_exact(&mut mask).await?;
    let mut payload = vec![0; len];
    server.read_exact(&mut payload).await?;
    for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    Ok((head[0], payload))
}

/// Skips the client's frames up to its Close frame, and returns its payload.
async fn read_close(server: &mut TcpStream) -> Vec<u8> {
    loop {
        let (head, payload) = timeout(EVENT_TIMEOUT, read_frame(server))
            .await
            .expect("no Close frame before the timeout")
            .expect("connection ended before a Close frame");
        if head & 0x0F == 0x8 {
            return payload;
        }
    }
}

/// Skips the client's frames up to its next whole binary message, which holds
/// STOMP, and returns its payload.
async fn read_stomp(server: &mut TcpStream) -> Vec<u8> {
    loop {
        let (head, payload) = timeout(EVENT_TIMEOUT, read_frame(server))
            .await
            .expect("no STOMP frame before the timeout")
            .expect("connection ended before a STOMP frame");
        if head == 0x82 {
            return payload;
        }
    }
}

async fn next_event(client: &mut WStompClient) -> WStompEvent {
    timeout(EVENT_TIMEOUT, client.recv())
        .await
        .expect("no event before the timeout")
        .expect("event channel closed")
}

#[actix_rt::test]
async fn reports_a_socket_closed_without_a_close_frame() {
    let (mut client, mut server) = connect().await;

    // Ends the stream without a Close frame (code 1006 on the other side).
    // The read half stays open, so the client's pings do not reset it.
    server.shutdown().await.unwrap();

    let event = next_event(&mut client).await;
    assert!(
        matches!(
            event,
            WStompEvent::Error(WStompError::WebsocketDropped(None))
        ),
        "{event:?}"
    );
}

#[actix_rt::test]
async fn reports_a_reset_connection_as_dropped() {
    let (mut client, mut server) = connect().await;

    // Waits for the first ping, sent at once, so that the client has nothing
    // to write when the reset comes: a failed ping would be reported instead.
    let mut ping = [0; 64];
    assert!(server.read(&mut ping).await.unwrap() > 0);

    // With a zero linger, closing sends a reset instead of a FIN.
    server.set_zero_linger().unwrap();
    drop(server);

    let event = next_event(&mut client).await;
    assert!(
        matches!(
            &event,
            WStompEvent::Error(WStompError::WebsocketDropped(Some(err)))
                if err.kind() == std::io::ErrorKind::ConnectionReset
        ),
        "{event:?}"
    );
}

#[actix_rt::test]
async fn reports_a_websocket_protocol_error() {
    let (mut client, mut server) = connect().await;

    // A frame with the reserved opcode 0x3.
    server.write_all(&[0x83, 0x00]).await.unwrap();

    let event = next_event(&mut client).await;
    assert!(
        matches!(event, WStompEvent::Error(WStompError::WsReceive(_))),
        "{event:?}"
    );
}

#[actix_rt::test]
async fn reports_and_answers_a_close_frame() {
    let (mut client, mut server) = connect().await;

    // Close with code 1000.
    server.write_all(&[0x88, 0x02, 0x03, 0xE8]).await.unwrap();

    let event = next_event(&mut client).await;
    assert!(
        matches!(
            event,
            WStompEvent::Error(WStompError::WebsocketClosed(Some(_)))
        ),
        "{event:?}"
    );
    // The answer echoes the code.
    assert_eq!(read_close(&mut server).await, [0x03, 0xE8]);
}

#[actix_rt::test]
async fn closes_the_websocket_when_the_app_drops_the_client() {
    let (client, mut server) = connect().await;

    drop(client);

    // Normal closure, code 1000.
    assert_eq!(read_close(&mut server).await, [0x03, 0xE8]);
}

#[actix_rt::test]
async fn a_send_the_server_takes_nothing_of_times_out() {
    let (mut client, _server) = connect_with(|config| config.ping_interval(1)).await;

    // Far more than the socket buffers hold, and the server reads nothing.
    let send = Message {
        content: ToServer::Send {
            destination: "/q".to_owned(),
            transaction: None,
            headers: None,
            body: Some(vec![b'x'; 16 << 20]),
        },
        extra_headers: Vec::new(),
    };
    client.send(send).await.unwrap();

    let event = next_event(&mut client).await;
    assert!(
        matches!(
            &event,
            WStompEvent::Error(WStompError::WsSend(WsProtocolError::Io(err)))
                if err.kind() == std::io::ErrorKind::TimedOut
        ),
        "{event:?}"
    );
}

#[actix_rt::test]
async fn every_stomp_frame_of_a_message_reaches_the_app() {
    let (mut client, mut server) = connect().await;

    // STOMP allows EOLs after a frame, before the next one.
    let frames = b"RECEIPT\nreceipt-id:1\n\n\0\n\r\n\nRECEIPT\nreceipt-id:2\n\n\0\n";
    server.write_all(&frame(0x82, frames)).await.unwrap();

    assert_receipt(&next_event(&mut client).await, 1);
    assert_receipt(&next_event(&mut client).await, 2);
}

#[actix_rt::test]
async fn a_heart_beat_is_not_an_error() {
    let (mut client, mut server) = connect().await;

    // A STOMP heart-beat, an EOL alone in a text message.
    server.write_all(&frame(0x81, b"\n")).await.unwrap();
    server.write_all(&receipt(1)).await.unwrap();

    assert_receipt(&next_event(&mut client).await, 1);
}

#[actix_rt::test]
async fn an_incomplete_stomp_frame_is_dropped_and_the_connection_stays() {
    let (mut client, mut server) = connect().await;

    // No NUL at the end.
    server
        .write_all(&frame(0x82, b"RECEIPT\nreceipt-id:1\n\n"))
        .await
        .unwrap();
    server.write_all(&receipt(2)).await.unwrap();

    let event = next_event(&mut client).await;
    match &event {
        WStompEvent::Error(err @ WStompError::IncompleteStompFrame) => {
            assert!(!err.is_fatal(), "{err}")
        }
        other => panic!("{other:?}"),
    }
    assert_receipt(&next_event(&mut client).await, 2);
}

fn assert_decoding_error(event: &WStompEvent) {
    match event {
        WStompEvent::Error(err @ WStompError::StompDecoding(_)) => {
            assert!(!err.is_fatal(), "{err}")
        }
        other => panic!("{other:?}"),
    }
}

#[actix_rt::test]
async fn a_header_that_is_not_utf8_is_reported_and_the_connection_stays() {
    let (mut client, mut server) = connect().await;

    // Headers are UTF-8 by the spec. A broker passes on whatever a publisher
    // set, so these bytes need not even come from the server itself, and a
    // broker redelivers what was not acknowledged on the next connection.
    let message = b"MESSAGE\ndestination:/q\nmessage-id:1\nsubscription:0\nx-bin:\xff\xfe\n\n\0";
    server.write_all(&frame(0x82, message)).await.unwrap();
    server.write_all(&receipt(2)).await.unwrap();

    assert_decoding_error(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 2);
}

#[actix_rt::test]
async fn the_frames_after_one_that_makes_no_sense_still_reach_the_app() {
    let (mut client, mut server) = connect().await;

    // A RECEIPT without its receipt-id, then a whole one, in one message.
    let frames = b"RECEIPT\n\n\0RECEIPT\nreceipt-id:2\n\n\0";
    server.write_all(&frame(0x82, frames)).await.unwrap();

    assert_decoding_error(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 2);
}

#[actix_rt::test]
async fn a_frame_that_does_not_parse_is_dropped_with_the_rest_of_its_message() {
    let (mut client, mut server) = connect().await;

    // Where a frame after one that does not parse starts is anybody's guess,
    // so receipt 1 goes with it; the next message is read as ever.
    let frames = b"NOT STOMP\n\n\0RECEIPT\nreceipt-id:1\n\n\0";
    server.write_all(&frame(0x82, frames)).await.unwrap();
    server.write_all(&receipt(2)).await.unwrap();

    assert_decoding_error(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 2);
}

#[actix_rt::test]
async fn credentials_reach_the_server_as_they_are() {
    let (_client, mut server) =
        connect_with(|config| config.login("DOMAIN\\user").passcode("pa:ss\\word")).await;

    // CONNECT headers are not escaped (STOMP 1.2, "Value Encoding").
    let connect = String::from_utf8(read_stomp(&mut server).await).unwrap();
    assert!(connect.starts_with("CONNECT\n"), "{connect:?}");
    assert!(connect.contains("\nlogin:DOMAIN\\user\n"), "{connect:?}");
    assert!(connect.contains("\npasscode:pa:ss\\word\n"), "{connect:?}");
}

#[actix_rt::test]
async fn a_connect_header_that_would_break_the_frame_is_refused_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());

    // Sent as it is, the token would end its line, and the rest would pass
    // for a header of its own.
    let config = WStompConfig::new(url).auth_token("token\nlogin:admin");
    let result = timeout(EVENT_TIMEOUT, config.build_and_connect())
        .await
        .expect("no result before the timeout");

    match result {
        Err(WStompConnectError::InvalidConnectHeader(name)) => assert_eq!(name, "Authorization"),
        Err(err) => panic!("{err}"),
        Ok(_) => panic!("connected"),
    }
    let accepted = timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(accepted.is_err(), "the client connected");
}

/// Whether a connection attempt failed for want of TLS support.
fn ssl_not_supported(result: &Result<WStompClient, WStompConnectError>) -> bool {
    use awc::error::{ConnectError, SendRequestError, WsClientError};

    matches!(
        result,
        Err(WStompConnectError::WsClientError(
            WsClientError::SendRequest(SendRequestError::Connect(ConnectError::SslIsNotSupported))
        ))
    )
}

#[cfg(feature = "rustls")]
#[actix_rt::test]
async fn a_wss_url_takes_tls_without_being_told() {
    // Nothing listens there, so the attempt fails, but only after TLS was
    // taken up for it.
    for url in ["wss://127.0.0.1:1/", "https://127.0.0.1:1/"] {
        let result = wstomp::connect(url).await;
        assert!(result.is_err(), "{url} connected");
        assert!(!ssl_not_supported(&result), "{url} found no TLS");
    }
}

#[cfg(not(feature = "rustls"))]
#[actix_rt::test]
async fn a_wss_url_needs_the_rustls_feature() {
    assert!(ssl_not_supported(
        &wstomp::connect("wss://127.0.0.1:1/").await
    ));
}

#[cfg(feature = "rustls")]
#[actix_rt::test]
async fn a_ca_certificate_that_is_not_one_is_a_connect_error() {
    use rustls::pki_types::CertificateDer;

    // Nothing listens there, so only an error before connecting passes.
    let config = WStompConfig::new("wss://127.0.0.1:1/".to_owned())
        .ssl()
        .ca_certs(vec![CertificateDer::from(b"not a certificate".to_vec())]);

    match config.build_and_connect().await {
        Err(err @ WStompConnectError::TlsConfig(_)) => {
            assert!(
                err.to_string().contains("CA certificate at index 0"),
                "{err}"
            )
        }
        Err(err) => panic!("{err}"),
        Ok(_) => panic!("connected"),
    }
}

#[actix_rt::test]
async fn a_connect_frame_from_the_app_that_would_break_is_refused() {
    let (mut client, mut server) = connect().await;

    // The NUL would end the CONNECT frame early, and what follows it would
    // pass for a SEND of its own.
    let connect = Connector::builder()
        .server("127.0.0.1:61613")
        .virtualhost("/")
        .headers(vec![(
            "x-id".to_owned(),
            "1\n\n\0SEND\ndestination:/q\n\n".to_owned(),
        )])
        .msg();
    client.send(connect).await.unwrap();
    client
        .send(ToServer::Disconnect { receipt: None }.into())
        .await
        .unwrap();

    match &next_event(&mut client).await {
        WStompEvent::Error(err @ WStompError::StompEncoding(_)) => {
            assert!(!err.is_fatal(), "{err}")
        }
        other => panic!("{other:?}"),
    }
    // Nothing of the CONNECT frame went out, only the frame after it.
    assert_eq!(read_stomp(&mut server).await, b"DISCONNECT\n\n\0");
}

#[actix_rt::test]
async fn reports_a_server_that_stops_answering_pings() {
    let started = Instant::now();

    // The server never answers, so once two pings in a row, a second apart,
    // got no answer, the connection is taken for dead.
    let (mut client, _server) = connect_with(|config| config.ping_interval(1)).await;

    let event = next_event(&mut client).await;
    assert!(
        matches!(event, WStompEvent::Error(WStompError::PingTimeout)),
        "{event:?}"
    );
    // Not after one unanswered ping: that may be just a late pong.
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(1900), "{elapsed:?}");
}

#[actix_rt::test]
async fn any_frame_from_the_server_counts_as_a_sign_of_life() {
    let (mut client, mut server) = connect_with(|config| config.ping_interval(1)).await;

    // The server never answers a ping, but sends a STOMP frame every one and a
    // half intervals: data is a sign of life too, and one interval with nothing
    // at all is not yet a dead connection.
    actix_rt::spawn(async move {
        for id in 0.. {
            if server.write_all(&receipt(id)).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
    });

    // Well past the two intervals that unanswered pings alone would allow.
    let deadline = Instant::now() + Duration::from_millis(4500);
    let mut receipts = 0;
    while let Ok(event) = timeout_at(deadline, client.recv()).await {
        assert_receipt(&event.expect("event channel closed"), receipts);
        receipts += 1;
    }
    assert!(receipts >= 3, "{receipts}");
}

#[actix_rt::test]
async fn an_app_that_stalls_is_not_taken_for_a_silent_server() {
    let (mut client, mut server) = connect_with(|config| config.ping_interval(1)).await;

    // One frame more than the event channel holds (100), so the handler waits
    // until the app takes an event. Nothing else comes, so after the stall the
    // overdue ping tick runs before anything is read.
    let frames: Vec<u8> = (0..101).flat_map(receipt).collect();
    server.write_all(&frames).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;

    for id in 0..101 {
        assert_receipt(&next_event(&mut client).await, id);
    }
    // The server answers no pings, so a timeout comes in the end, but two
    // intervals after the stall, not queued right behind the frames.
    let event = timeout(Duration::from_millis(500), client.recv()).await;
    assert!(event.is_err(), "{event:?}");
}

#[actix_rt::test]
async fn a_frame_over_the_size_limit_is_dropped_and_the_connection_stays() {
    let (mut client, mut server) = connect().await;

    server
        .write_all(&frame(0x82, &vec![b'x'; OVERSIZED]))
        .await
        .unwrap();
    server.write_all(&receipt(1)).await.unwrap();

    assert_overflow(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 1);
}

#[actix_rt::test]
async fn a_fragmented_message_over_the_size_limit_is_dropped_whole() {
    let (mut client, mut server) = connect().await;
    let oversized = vec![b'x'; OVERSIZED];

    // The first fragment is too big. The codec never sees it, so it reports
    // the fragments after it as ones of no message.
    server.write_all(&frame(0x02, &oversized)).await.unwrap();
    server.write_all(&frame(0x00, b"x")).await.unwrap();
    server.write_all(&frame(0x80, b"\0")).await.unwrap();
    // A middle fragment is too big: what came before it goes too, and the
    // last fragment must not make a frame of its own.
    server
        .write_all(&frame(0x02, b"RECEIPT\nreceipt-id:"))
        .await
        .unwrap();
    server.write_all(&frame(0x00, &oversized)).await.unwrap();
    server.write_all(&frame(0x80, b"2\n\n\0")).await.unwrap();
    server.write_all(&receipt(3)).await.unwrap();

    assert_overflow(&next_event(&mut client).await);
    assert_overflow(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 3);
}

#[actix_rt::test]
async fn a_message_growing_past_the_message_size_limit_is_dropped_whole() {
    let (mut client, mut server) = connect_with(|config| config.max_message_size(64)).await;

    // Each frame is small, the message they make up is not. Were the last
    // fragment not skipped, its NUL alone would be a STOMP frame gone wrong.
    server
        .write_all(&frame(0x02, b"RECEIPT\nreceipt-id:"))
        .await
        .unwrap();
    server.write_all(&frame(0x00, &[b'1'; 50])).await.unwrap();
    server.write_all(&frame(0x80, b"\n\n\0")).await.unwrap();
    server.write_all(&receipt(2)).await.unwrap();

    assert_overflow(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 2);
}

#[actix_rt::test]
async fn a_message_in_one_frame_is_held_to_the_message_size_limit_too() {
    // The size of `receipt(2)`, which is let through.
    let (mut client, mut server) = connect_with(|config| config.max_message_size(23)).await;

    // Well within the frame size limit.
    server
        .write_all(&frame(0x82, b"RECEIPT\nreceipt-id:dropped\n\n\0"))
        .await
        .unwrap();
    server.write_all(&receipt(2)).await.unwrap();

    assert_overflow(&next_event(&mut client).await);
    assert_receipt(&next_event(&mut client).await, 2);
}

#[actix_rt::test]
async fn a_fragmented_message_is_put_together() {
    let (mut client, mut server) = connect().await;

    server
        .write_all(&frame(0x02, b"RECEIPT\nrec"))
        .await
        .unwrap();
    server.write_all(&frame(0x00, b"eipt-id:")).await.unwrap();
    server.write_all(&frame(0x80, b"1\n\n\0")).await.unwrap();

    assert_receipt(&next_event(&mut client).await, 1);
}

#[actix_rt::test]
async fn a_larger_frame_size_limit_lets_a_big_message_through() {
    let (mut client, mut server) =
        connect_with(|config| config.max_frame_size(OVERSIZED + 1024)).await;

    let mut message = b"MESSAGE\ndestination:/q\nmessage-id:1\nsubscription:0\n\n".to_vec();
    message.resize(message.len() + OVERSIZED, b'x');
    message.push(0);
    server.write_all(&frame(0x82, &message)).await.unwrap();

    let event = next_event(&mut client).await;
    assert!(
        matches!(&event, WStompEvent::Message(message)
            if matches!(&message.content, FromServer::Message { body: Some(body), .. } if body.len() == OVERSIZED)),
        "{event:?}"
    );
}

#[actix_rt::test]
async fn a_huge_ping_interval_leaves_the_client_working() {
    let (mut client, mut server) = connect_with(|config| config.ping_interval(u64::MAX)).await;

    server.write_all(&receipt(1)).await.unwrap();

    assert_receipt(&next_event(&mut client).await, 1);
}
