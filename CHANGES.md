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
* `WStompError::is_fatal`, whether the connection is gone after the error.

### Changed

* `WStompClient::send` returns its `SendError` boxed, as it is large.
* `WStompError::IncompleteStompFrame` no longer ends the connection: only the
  incomplete data is dropped, as documented.
* Any frame from the server counts as a sign of life, not only a pong, and
  `PingTimeout` comes only after two pings in a row with no answer and
  nothing else received (it was one interval without a pong). Pings are
  counted, not time measured, so a stall of the client itself, e.g. while
  the app does not take its events, is not taken for a silent server.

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
