use actix_codec::Framed;
use actix_http::Uri;
use async_stomp::{Message, ToServer};
use awc::{BoxedSocket, error::HttpError, ws::Codec};
use std::time::Duration;
use tokio::sync::mpsc::{self, Receiver, Sender, error::SendError};

use crate::{WStompConfig, stomp_handler::stomp_handler_task, wstomp_event::WStompEvent};

/// Ping interval of a client made by [`WStompClient::from_framed`].
pub(crate) const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(20);

/// Largest WebSocket message a client made by [`WStompClient::from_framed`]
/// accepts, in bytes: 100 MiB, as async-stomp's own limit on a STOMP frame.
pub(crate) const DEFAULT_MAX_MESSAGE_SIZE: usize = 100 * 1024 * 1024;

/// Shortest ping interval: a shorter one counts as this.
const MIN_PING_INTERVAL: Duration = Duration::from_secs(1);

/// Longest ping interval: a longer one counts as this, so that no timer
/// arithmetic can overflow.
const MAX_PING_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The sending half of a [`WStompClient`] split with
/// [`WStompClient::into_split`]: STOMP frames go to the server through it.
pub type WStompSender = Sender<Message<ToServer>>;
/// The receiving half of a [`WStompClient`] split with
/// [`WStompClient::into_split`]: the events of the connection come out of it.
pub type WStompReceiver = Receiver<WStompEvent>;

/// Your client which reads websocket and produces STOMP messages. Also takes STOMP messages from you and sends it through websocket
#[derive(Debug)]
pub struct WStompClient {
    /// Send STOMP frames to the server with this.
    tx: WStompSender,
    /// Receive STOMP frames from the server with this.
    rx: WStompReceiver,
}

impl WStompClient {
    /// Starts the configuration of a connection to `url`, the same as
    /// [`WStompConfig::new`].
    pub fn builder<U>(url: U) -> WStompConfig<U>
    where
        Uri: TryFrom<U>,
        <Uri as TryFrom<U>>::Error: Into<HttpError>,
    {
        WStompConfig::new(url)
    }

    /// Creates a new STOMP client based on a websocket connection made by awc client.
    ///
    /// You can use this struct directly by passing the `Framed` object you get from `awc` into this constructor.
    /// This will create a background worker in actix system (on current thread), which will encode and decode STOMP messages for you.
    /// It also manages websocket ping-pong heartbeat, with a ping every 20 seconds
    /// (see [`Self::from_framed_with_ping_interval`] for another interval).
    ///
    /// A message over 100 MiB, whether in one frame or in several, is dropped
    /// and reported as [`crate::WStompError::WsReceive`] with `Overflow`; a
    /// connection made by [`WStompConfig`] takes its limit from
    /// [`WStompConfig::max_message_size`].
    ///
    /// NOTE: This method does not perform automatic reconnection.
    /// Install a callback via [WStompConfig::on_reconnect] and call
    /// `build_and_connect` to auto-reconnect.
    pub fn from_framed(ws_framed: Framed<BoxedSocket, Codec>) -> Self {
        Self::from_framed_with_ping_interval(ws_framed, DEFAULT_PING_INTERVAL)
    }

    /// Like [`Self::from_framed`], but sends a WebSocket ping every
    /// `ping_interval` instead of every 20 seconds. An interval below a second
    /// counts as a second, and one above a day as a day.
    ///
    /// When two pings in a row get no answer, and nothing else arrives either,
    /// the connection ends with [`crate::WStompError::PingTimeout`]; when a
    /// frame takes longer than two intervals to send, with
    /// [`crate::WStompError::WsSend`]. Pings wait behind the frames the client
    /// sends, so keep the interval well above the time the largest one takes
    /// to upload.
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use wstomp::WStompClient;
    ///
    /// let (_response, framed) = awc::Client::new()
    ///     .ws("ws://127.0.0.1:15674/ws")
    ///     .connect()
    ///     .await?;
    /// let client = WStompClient::from_framed_with_ping_interval(framed, Duration::from_secs(5));
    /// # Ok(())
    /// # }
    /// ```
    pub fn from_framed_with_ping_interval(
        ws_framed: Framed<BoxedSocket, Codec>,
        ping_interval: Duration,
    ) -> Self {
        Self::spawn(ws_framed, ping_interval, DEFAULT_MAX_MESSAGE_SIZE)
    }

    /// Spawns the task that handles the connection, and returns its client.
    pub(crate) fn spawn(
        ws_framed: Framed<BoxedSocket, Codec>,
        ping_interval: Duration,
        max_message_size: usize,
    ) -> Self {
        let ping_interval = ping_interval.clamp(MIN_PING_INTERVAL, MAX_PING_INTERVAL);

        // Channel for you to send STOMP frames to the handler task
        let (app_tx, app_rx) = mpsc::channel::<Message<ToServer>>(100);

        // Channel for the handler task to send STOMP frames back to you
        let (stomp_tx, stomp_rx) = mpsc::channel::<WStompEvent>(100);

        // Spawn the task that handles all the low-level logic.
        actix_rt::spawn(stomp_handler_task(
            ws_framed,
            app_rx,
            stomp_tx,
            ping_interval,
            max_message_size,
        ));

        Self {
            tx: app_tx,
            rx: stomp_rx,
        }
    }

    /// Waits for the next event of the connection: a STOMP frame from the
    /// server, or an error. `None` once the connection is over and its last
    /// event has been taken.
    pub async fn recv(&mut self) -> Option<WStompEvent> {
        self.rx.recv().await
    }

    /// Sends a STOMP frame to the server. Fails when the connection has ended,
    /// and then the error holds the frame, boxed as it is large.
    pub async fn send(
        &self,
        value: Message<ToServer>,
    ) -> Result<(), Box<SendError<Message<ToServer>>>> {
        self.tx.send(value).await.map_err(Box::new)
    }

    /// Splits the client into its receiver and sender. Dropping the receiver
    /// closes the connection, as nobody would hear of its events any more.
    pub fn into_split(self) -> (WStompReceiver, WStompSender) {
        (self.rx, self.tx)
    }
}
