<!-- markdownlint-configure-file { "no-duplicate-heading": { "siblings_only": true } } -->

<!-- markdownlint-disable-next-line first-line-h1 -->
## 0.3.0 - 2026-12-14

### Security

* A header from the server that was not valid UTF-8 panicked the connection's
  task, so any publisher on a shared destination could take it down.
* A server could run the client out of memory with a message split into many
  frames; `WStompConfig::max_message_size` now bounds it.
* `WStompConnectError::InvalidConnectHeader`: a CONNECT header with a CR, LF
  or NUL, or a colon in its name, is refused: it would add headers or frames.
* Replaced the unmaintained `backoff` crate, and with it `instant`, with a
  backoff of its own (RUSTSEC-2025-0012, RUSTSEC-2024-0384).

### Breaking

* `WStompError`, `WStompEvent`, `WStompConnectError`, `ReconnectControl` and
  `WStompConfigOpts` are `#[non_exhaustive]`: match them with a wildcard arm.
* `WStompClient::send` returns its `SendError` boxed.
* `wstomp::stomp` re-exports async-stomp 0.7: `FromServer::Message` has an
  `ack` field, and `ClientCodec` is made with `ClientCodec::new()`.
* `WStompError::IncompleteStompFrame` and `StompDecoding` no longer end the
  connection: check `WStompError::is_fatal` before reconnecting.
* Dropping the client, or the receiver of a split one, closes the connection,
  so an app that only sends has to keep its receiver and read it.
* A client certificate without its key, or a key without its certificate,
  fails with `WStompConnectError::TlsConfig`.
* A WebSocket message over 100 MiB is dropped, see
  `WStompConfig::max_message_size`.

### Added

* `WStompConfig::ping_interval` sets the WebSocket ping interval, 20 seconds
  by default, as does `WStompClient::from_framed_with_ping_interval`.
* `WStompConfig::max_frame_size` and `max_message_size` limit the WebSocket
  frames and messages accepted, 64 KiB and 100 MiB by default.
* `WStompError::is_fatal`, whether the connection is gone after the error.
* `WStompError::WebsocketDropped`: the connection ended without a Close frame.
* `WStompConnectError::TlsConfig`: a certificate or key rustls cannot use.
* `WStompConfigOpts`, `NoReconnect` and `Reconnecting` are exported, and every
  public type implements `Debug`, leaving secrets out.

### Changed

* Any frame from the server counts as a sign of life, not only a pong, and
  `PingTimeout` comes after two pings in a row went unanswered.

### Fixed

* A connection that ended without a Close frame, or failed with a WebSocket
  protocol error, went unnoticed until the ping check.
* A message in a frame over the size limit was dropped without a word, and
  the frames after it waited for the next ping.
* Only the first STOMP frame of a WebSocket message reached the app, and a
  heart-beat ended the connection.
* A Close frame from the server went unanswered.
* A send stuck on a server that stopped reading went unnoticed; it now ends
  the connection with `WStompError::WsSend` after two ping intervals.
* A failed send of an app frame was reported as `WsReceive`, not `WsSend`.
* A SEND in a transaction sent its `transaction` header as `id`.
* A SEND body with NUL bytes was cut at the first NUL, for want of a
  `content-length` header.
* Login, passcode and other CONNECT headers were escaped, so a `:` or `\` in
  them reached the server altered.
* A login set without a passcode, or a passcode without a login, was left
  out of the CONNECT frame.
* The TLS client installed aws-lc-rs as the process's crypto provider, and
  panicked when rustls was built with both aws-lc-rs and ring.
* A certificate or key that rustls could not use panicked, ending the
  reconnect loop of a client with a reconnect callback.
* A `wss://` or `https://` URL failed with "SSL is not supported" unless
  `WStompConfig::ssl` was set.
* `WStompConnectError::ConnectMessageFailed` read as a receive error.

### Internals

* Updated the dependencies.
* Declared the tokio `sync` and actix-http `ws` features wstomp uses.

## 0.2.0 - 2026-04-30

### Added

* Reconnect with callback installed via `WStompConfig::on_reconnect`.
  The reconnect loop is then spawned by `WStompConfig::build_and_connect`,
  which in the reconnecting state returns a `WStompReconnectHandle`
  instead of a `WStompClient`.
* Certificate authentication - `connect_ssl_with_cert`.

## 0.1.0 - 2025-11-18

* Initial release
* Connects to STOMP servers over WebSocket using [`awc`](https://crates.io/crates/awc).
* Handles all STOMP protocol encoding and decoding via [`async-stomp`](https://crates.io/crates/async-stomp).
* Manages WebSocket ping/pong heartbeats automatically in a background task.
* Provides a simple `tokio::mpsc` channel-based API ([`WStompClient`]) for sending and receiving STOMP frames.
* Connection helpers for various authentication methods
* Optional `rustls` feature for SSL connections, with helpers that force HTTP/1.1 for compatibility with servers like SockJS.
