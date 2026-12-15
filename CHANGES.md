<!-- markdownlint-configure-file { "no-duplicate-heading": { "siblings_only": true } } -->

<!-- markdownlint-disable-next-line first-line-h1 -->
## 0.3.0 - Unreleased

### Added

* `WStompConfig::ping_interval` sets how often a WebSocket ping is sent; it
  was fixed at 20 seconds, which is still the default.
  `WStompClient::from_framed_with_ping_interval` does the same for a
  connection made with `awc` directly.
* `WStompConfig::max_frame_size` sets the largest WebSocket frame the client
  accepts, 64 KiB by default as in `awc`.
* `WStompConfig::max_message_size` sets the largest WebSocket message the
  client accepts, in one frame or several, 100 MiB by default.
* `WStompError::is_fatal`, whether the connection is gone after the error.
* `WStompConnectError::InvalidConnectHeader`: a login, passcode, token or
  other CONNECT header that holds a CR, LF or NUL, or a header name that
  holds a colon, is refused before connecting. CONNECT headers are sent
  unescaped, so such a byte would break the frame, or let the rest pass for
  headers or frames of its own. A CONNECT frame the app sends itself is
  refused the same way, as `WStompError::StompEncoding`.
* `WStompConnectError::TlsConfig`: the TLS configuration cannot be built
  from the certificates and key given.
* `WStompConfigOpts`, `NoReconnect` and `Reconnecting` are exported, and
  every public type implements `Debug`, with the secrets left out.

### Changed

* `WStompError`, `WStompEvent`, `WStompConnectError`, `ReconnectControl` and
  `WStompConfigOpts` are `#[non_exhaustive]`: match them with a wildcard arm.
* `async-stomp` 0.7, which `wstomp::stomp` re-exports. Changes there that
  may need changes in code: `FromServer::Message` has an `ack` field, the
  value to acknowledge the message with in STOMP 1.2, which may differ from
  `message_id`; `ClientCodec` is made with `ClientCodec::new()`; `Connector`
  and `Subscriber` are plain builders, no longer made with `typed-builder`.
* Login, passcode, token and other CONNECT headers are sent as they are, as
  STOMP 1.2 requires. Before, they were escaped, so a `:` or `\` in them
  reached the server altered. Headers of the CONNECTED frame are read as
  they are too.
* `WStompClient::send` returns its `SendError` boxed, as it is large.
* `WStompError::IncompleteStompFrame` no longer ends the connection: only the
  incomplete data is dropped, as documented.
* `WStompError::StompDecoding` no longer ends the connection either: only the
  frame that cannot be decoded is dropped, or, when it does not even parse,
  the rest of the WebSocket message it came in. Before, a message the client
  could not read, redelivered by the broker on every reconnect, kept the
  client from ever staying connected.
* Any frame from the server counts as a sign of life, not only a pong, and
  `PingTimeout` comes only after two pings in a row with no answer and
  nothing else received (it was one interval without a pong). Pings are
  counted, not time measured, so a stall of the client itself, e.g. while
  the app does not take its events, is not taken for a silent server.
* The reconnect loop spaces its attempts with a backoff of its own, not the
  `backoff` crate, which is unmaintained (RUSTSEC-2025-0012) and brought in
  `instant`, unmaintained too, and an old `rand`. The waits are as before,
  each spread at random by up to half the interval either way, which
  `WStompConfig::retry_max_interval` now documents.

### Fixed

* A connection that ends without a Close frame, or fails with a WebSocket
  protocol error, is reported at once, as `WStompError::WebsocketDropped` or
  `WStompError::WsReceive`. Before, both went unnoticed until the ping check
  (20 to 40 seconds later) reported `PingTimeout`. `WebsocketDropped` holds
  the I/O error when the connection failed (e.g. was reset) rather than ended.
* A message in a frame over the size limit is reported as
  `WStompError::WsReceive` with `Overflow`, which does not end the
  connection. Before, it was dropped without a word, and the frames after it
  waited for the next ping.
* A message in many frames, each within the frame size limit, is held as a
  whole to `WStompConfig::max_message_size`. Before, the client gathered its
  frames without limit, so a server could make it run out of memory.
* Every STOMP frame in a WebSocket message reaches the app, not only the
  first. EOLs between frames are skipped, and so is a heart-beat, an EOL
  alone, which ended the connection as an incomplete frame.
* The client answers a Close frame from the server with one, as RFC 6455
  requires.
* Dropping the client, or its receiver, closes the WebSocket. Before, the
  connection stayed open as long as the server answered pings.
* A frame that takes longer than two ping intervals to send ends the
  connection with `WStompError::WsSend` (a `TimedOut` I/O error). Before, a
  server that stopped reading went unnoticed while a send was stuck.
* A failed send of an app frame is reported as `WStompError::WsSend`, not
  `WStompError::WsReceive`.
* A frame with a header that is not valid UTF-8, which a broker may pass on
  from any publisher, is reported as `WStompError::StompDecoding`. Before,
  it panicked the connection's task: the connection ended without an event,
  and in a build with `panic = "abort"` so did the process.
* A SEND in a transaction is bound to it. Its `transaction` header went out
  as `id`, so the message was published at once, and an ABORT did not take
  it back.
* A SEND with NUL bytes in its body carries a `content-length` header,
  without which the broker cut the body at the first NUL.
* The TLS client of `WStompConfig::ssl` and the `connect_ssl*` helpers uses
  the rustls crypto provider the app installed, or else aws-lc-rs. Before,
  it installed aws-lc-rs for the whole process, and panicked when rustls
  was built with both aws-lc-rs and ring and the app had installed none.
* A CA certificate, or a client certificate and key, that rustls cannot use
  is reported as `WStompConnectError::TlsConfig`. Before, it panicked the
  caller's task or, with a reconnect callback, the reconnect loop, which
  then ended without a word. A client certificate given without its key, or
  a key without its certificate, is refused the same way; before, the
  client connected without client authentication.
* A `wss://` or `https://` URL failed with "SSL is not supported" unless
  `WStompConfig::ssl` was set, even with the `rustls` feature.
* `WStompConnectError::ConnectMessageFailed` read as a receive error,
  though the CONNECT frame failed to be sent.
* A login set without a passcode, or a passcode without a login, was left
  out of the CONNECT frame. Each now goes out on its own.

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
