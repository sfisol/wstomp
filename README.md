# wstomp

A STOMP-over-WebSocket client library for Rust, built on top of `awc` and `async-stomp`.

[![crates.io](https://img.shields.io/crates/v/wstomp)](https://crates.io/crates/wstomp)
[![Documentation](https://docs.rs/wstomp/badge.svg)](https://docs.rs/wstomp)
![MIT or Apache 2.0 licensed](https://img.shields.io/crates/l/wstomp.svg)
[![Dependency Status](https://deps.rs/crate/wstomp/0.3.0/status.svg)](https://deps.rs/crate/wstomp/0.3.0)
[![CI](https://github.com/sfisol/wstomp/actions/workflows/pipeline.yaml/badge.svg)](https://github.com/sfisol/wstomp/actions/workflows/pipeline.yaml)
[![downloads](https://img.shields.io/crates/d/wstomp.svg)](https://crates.io/crates/wstomp)

This crate provides a simple client to connect to a STOMP-enabled WebSocket server (like RabbitMQ over Web-STOMP, or ActiveMQ). It handles the WebSocket connection, STOMP frame encoding/decoding, and WebSocket heartbeat (ping/pong) for you.

## Features

* Connects to STOMP servers over WebSocket using [`awc`](https://crates.io/crates/awc).
* Handles all STOMP protocol encoding and decoding via [`async-stomp`](https://crates.io/crates/async-stomp).
* Manages WebSocket ping/pong heartbeats automatically in a background task.
* Provides a simple `tokio::mpsc` channel-based API ([`WStompClient`]) for sending and receiving STOMP frames.
* Connection helpers for various authentication methods:
  * [`connect`]: Anonymous connection.
  * [`connect_with_pass`]: Login and passcode authentication.
  * [`connect_with_token`]: Authentication using an authorization token header.
  * [`WStompConfig::auth_token_fn`]: Dynamic token provider — refreshes credentials on every (re)connect.
* Reconnects with exponential backoff once a callback is installed via [`WStompConfig::on_reconnect`].
* Limits the size of WebSocket frames and messages ([`WStompConfig::max_frame_size`], [`WStompConfig::max_message_size`]), so a server cannot exhaust the memory.
* Tells the errors that end the connection from those that lose a single frame ([`WStompError::is_fatal`]).
* `rustls` feature, on by default, for `wss://` connections, over HTTP/1.1 for compatibility with servers like SockJS.

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
wstomp = "0.3"
actix-rt = "2.0"
```

The `rustls` feature, for `wss://` connections, is on by default. To build without TLS, turn the default features off:

```toml
[dependencies]
wstomp = { version = "0.3", default-features = false }
```

## Usage

Here is a basic example of connecting, subscribing to a topic and receiving messages.

```rust,no_run
use wstomp::{
    connect_with_pass,
    stomp::{FromServer, Message, ToServer, client::Subscriber},
    WStompEvent,
};

#[actix_rt::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = "ws://127.0.0.1:15674/ws/websocket"; // Example: RabbitMQ Web-STOMP (Note the "/websocket" suffix)
    let login = "guest".to_string();
    let passcode = "guest".to_string();

    // 1. Connect to the server
    println!("Connecting to {}...", url);
    let mut client = connect_with_pass(url, login, passcode)
        .await
        .expect("Failed to connect");

    println!("Connected! Subscribing...");

    // 2. Create a SUBSCRIBE frame
    let subscribe_frame = Subscriber::builder()
        .destination("queue.test")
        .id("subscription-1")
        .subscribe();

    // 3. Send the SUBSCRIBE frame
    client.send(subscribe_frame).await?;

    println!("Subscribed! Waiting for messages...");

    // 4. Listen for incoming messages
    while let Some(event) = client.recv().await {
        match event {
            // Receive messages from the server
            WStompEvent::Message(msg) => {
                match msg.content {
                    FromServer::Message {
                        destination,
                        message_id,
                        subscription,
                        body,
                        ..
                    } => {
                        println!("\n--- NEW MESSAGE ---");
                        println!("Destination: {}", destination);
                        println!("Subscription: {}", subscription);
                        println!("Message ID: {}", message_id);
                        if let Some(body_bytes) = body {
                            println!("Body: {}", String::from_utf8_lossy(&body_bytes));
                        }
                    }
                    FromServer::Receipt { receipt_id } => {
                        println!("Received receipt: {}", receipt_id);
                    }
                    FromServer::Connected { .. } => {
                        println!("Received CONNECTED frame (usually the first message)");
                    }
                    FromServer::Error { message, body, .. } => {
                        println!("Received ERROR frame: {}", message.unwrap_or_default());
                        if let Some(body_bytes) = body {
                            println!("Error Body: {}", String::from_utf8_lossy(&body_bytes));
                        }
                        break;
                    }
                    other => println!("Received other frame: {:?}", other),
                }
            }
            // Handle errors
            WStompEvent::Error(err) if !err.is_fatal() => {
                // A warning, e.g. a dropped incomplete STOMP frame: the connection stays up
                eprintln!("Warning: {}", err);
            }
            WStompEvent::Error(err) => {
                // The connection is gone
                eprintln!("Connection error: {}", err);
                break;
            }
            // `WStompEvent` is `#[non_exhaustive]`: later versions may add events
            _ => {}
        }
    }

    Ok(())
}
```

### Connection with an Auth Token

If you need to pass an `Authorization` header (or any custom header):

```rust,no_run
use wstomp::connect_with_token;

#[actix_rt::main]
async fn main() {
    let url = "ws://my-server.com/ws/websocket";
    let token = "my-secret-token";

    let client = connect_with_token(url, token)
        .await
        .expect("Failed to connect");

    // ... use client
}
```

### Connection with SSL (`rustls` feature)

With the `rustls` feature, on by default, a `wss://` URL connects over TLS through any of the helpers, the `connect_ssl_*` ones included.

The TLS client speaks HTTP/1.1 only, which can be necessary for compatibility with some WebSocket servers (like those using SockJS).

```rust,no_run
# #[cfg(feature = "rustls")] {

// Make sure to enable the "rustls" feature in Cargo.toml
use wstomp::connect_ssl_with_pass;

#[actix_rt::main]
async fn main() {
    let url = "wss://secure-server.com/ws";
    let login = "user".to_string();
    let passcode = "pass".to_string();

    let client = connect_ssl_with_pass(url, login, passcode)
        .await
        .expect("Failed to connect with SSL");

    println!("Connected securely!");
    // ... use client
}

# }
```

### Auto-reconnect

Install a callback via [`WStompConfig::on_reconnect`] and call `build_and_connect` to automatically perform a full reconnect upon errors. The callback receives the result of each connection attempt and returns a [`ReconnectControl`] value that drives the loop.

```rust,no_run
use wstomp::{ReconnectControl, WStompClient, WStompConfig, WStompConnectError, WStompReconnectHandle};

#[actix_rt::main]
async fn main() {
    let url = "wss://secure-server.com/ws";
    let session_token = "session_token";

    let cb = move |wstomp_client_res: Result<WStompClient, WStompConnectError>| {
        async move {
            match wstomp_client_res {
                Ok(client) => {
                    // Use the client; when the session ends, Continue triggers a reconnect.
                    ReconnectControl::Continue
                }
                Err(err) => {
                    eprintln!("Connection failed: {}", err);
                    // Return Stop to give up, or Continue to keep retrying with backoff.
                    ReconnectControl::Continue
                }
            }
        }
    };

    // Returns immediately with a handle; the reconnection loop runs in the background.
    let _handle: WStompReconnectHandle = WStompConfig::new(url)
        .ssl()
        .auth_token(session_token)
        .on_reconnect(cb)
        .build_and_connect()
        .expect("Failed to start reconnection loop");

    // Keep _handle alive for as long as the loop should run.
    // Dropping it (or calling _handle.abort()) stops the loop.
}
```

## Error Handling

The connection functions ([`connect`], [`connect_ssl`], etc.) return a `Result<WStompClient, WStompConnectError>`.

Once connected, [`WStompClient::recv`] yields [`WStompEvent`] items, each a message or a [`WStompError`].

* **`WStompConnectError`**: An error that occurs during the initial WebSocket and STOMP `CONNECT` handshake. `InvalidConnectHeader` means a login, passcode, token or other `CONNECT` header holds a CR, LF or NUL, or a header name a colon: `CONNECT` headers are sent unescaped, so it is refused before connecting. `TlsConfig` means the certificates or key given for an SSL connection cannot be used, or a client certificate came without its key.

* **`WStompError`**: An error that occurs *after* a successful connection.
  * `WsReceive` / `WsSend`: A WebSocket protocol error. `WsReceive` with `Overflow` means a message over a size limit was dropped: one of its frames was over 64 KiB (or as set with `WStompConfig::max_frame_size`), or the whole message over 100 MiB (or as set with `WStompConfig::max_message_size`); the connection stays up. `WsSend` with a `TimedOut` I/O error means a frame took longer than two ping intervals to send.
  * `StompDecoding` / `StompEncoding`: A STOMP frame decoding/encoding error. A frame that cannot be decoded is dropped, or, when it does not even parse, the rest of the WebSocket message it came in; the connection stays up.
  * `IncompleteStompFrame`: A warning indicating that data was received but was not enough to form a complete STOMP frame. The client has dropped this data. This is often safe to ignore or log as a warning.
  * `WebsocketClosed`: WebSocket was closed, possibly a reason from `awc` library is inside.
  * `WebsocketDropped`: The connection ended without a WebSocket Close frame (abnormal closure, code 1006): the server or something in between dropped it. Holds the I/O error when the connection failed (e.g. was reset) rather than ended.
  * `PingFailed`: Couldn't send ping through the WebSocket protocol.
  * `PingTimeout`: Two pings in a row got no answer, and nothing else arrived either. Pings go every 20 seconds, or as set with `WStompConfig::ping_interval`.

  `WStompError::is_fatal` tells whether the connection is gone after the error: every error ends it except `StompEncoding`, `StompDecoding`, `IncompleteStompFrame` and `WsReceive` with `Overflow`, each of which loses a single frame or message.

## License

This crate is licensed under "MIT" or "Apache-2.0".
