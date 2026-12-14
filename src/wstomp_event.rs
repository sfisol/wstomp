//! The events a [`WStompClient`](crate::WStompClient) yields, and the errors
//! of connecting and of a connection.

use async_stomp::{FromServer, Message, ToServer};
use awc::{
    error::{WsClientError, WsProtocolError},
    ws::CloseReason,
};
use tokio::sync::mpsc::error::SendError;

/// An error of connecting: of the WebSocket handshake, the CONNECT frame or
/// the TLS configuration, or the end of the reconnection attempts.
#[derive(Debug)]
#[non_exhaustive]
pub enum WStompConnectError {
    /// The WebSocket connection failed, or the server refused the upgrade
    /// (from awc)
    WsClientError(WsClientError),
    /// The CONNECT frame could not be handed over, as the connection had
    /// already ended. Holds the frame.
    ConnectMessageFailed(Box<SendError<Message<ToServer>>>),
    /// A CONNECT header, named here, holds a CR, LF or NUL, or a colon in its
    /// name. CONNECT headers are sent unescaped, so it would break the frame:
    /// nothing was sent.
    InvalidConnectHeader(String),
    /// The TLS configuration cannot be built: a CA certificate, or the client
    /// certificate and key, that rustls cannot use, or only one of the client
    /// certificate and its key. Only with the `rustls` feature.
    TlsConfig(anyhow::Error),
    /// The reconnection loop gave up, as `retry_max_elapsed_time` was up
    ReconnectionLimit,
}

/// Custom enum combine events in WebSocket and STOMP
#[derive(Debug)]
#[non_exhaustive]
pub enum WStompEvent {
    /// Regular message from STOMP protocol
    Message(Message<FromServer>),
    /// WebSocket or STOMP error combined
    Error(WStompError),
}

impl From<WStompError> for WStompEvent {
    fn from(err: WStompError) -> Self {
        Self::Error(err)
    }
}

/// Custom error type to combine WebSocket and STOMP errors.
#[derive(Debug)]
#[non_exhaustive]
pub enum WStompError {
    /// Error during receiving websocket frames (from awc)
    WsReceive(WsProtocolError),
    /// Error during sending websocket frames (from awc)
    WsSend(WsProtocolError),
    /// Error while decoding (receiving) STOMP message (from async-stomp)
    ///
    /// Only the frame is lost, or, when it did not even parse, the rest of the
    /// WebSocket message it came in. The connection stays up.
    StompDecoding(anyhow::Error),
    /// Error while encoding (sending) STOMP message: a CONNECT frame with a
    /// header that cannot be sent (see
    /// [`WStompConnectError::InvalidConnectHeader`])
    StompEncoding(anyhow::Error),
    /// Incomplete STOMP frame received through WebSocket
    ///
    /// This is a warning that WebSocket protocol finished receiving data, but STOMP protocol
    /// doesn't recognize it as a full STOMP message. The data is dropped and the connection
    /// stays up. Should not happen, can be ignored in most cases.
    IncompleteStompFrame,
    /// Websocket closed connection (with reason)
    WebsocketClosed(Option<CloseReason>),
    /// Websocket connection ended without a Close frame (abnormal closure,
    /// code 1006): the server or something in between dropped it. Holds the
    /// I/O error when the connection failed (e.g. was reset) rather than ended.
    WebsocketDropped(Option<std::io::Error>),
    /// Can't send ping, probably network problems
    PingFailed(anyhow::Error),
    /// Two pings in a row got no answer, and nothing else arrived either
    PingTimeout,
}

impl WStompError {
    /// Whether the connection is gone after this error. Every error ends it
    /// except those that lose a single frame or message:
    /// [`Self::StompEncoding`], the frame the app tried to send;
    /// [`Self::StompDecoding`], a frame from the server that could not be
    /// read; [`Self::IncompleteStompFrame`], data that was not a whole STOMP
    /// frame; and [`Self::WsReceive`] with [`WsProtocolError::Overflow`], a
    /// message over a size limit (see [`crate::WStompConfig::max_frame_size`]
    /// and [`crate::WStompConfig::max_message_size`]).
    pub fn is_fatal(&self) -> bool {
        !matches!(
            self,
            Self::StompEncoding(_)
                | Self::StompDecoding(_)
                | Self::IncompleteStompFrame
                | Self::WsReceive(WsProtocolError::Overflow)
        )
    }
}

impl std::fmt::Display for WStompConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WsClientError(WsClientError::InvalidResponseStatus(status)) => write!(
                f,
                "WebSocket connection error: server rejected upgrade with HTTP {}",
                status
            ),
            Self::WsClientError(err) => write!(f, "WebSocket connection error: {}", err),
            Self::ConnectMessageFailed(msg) => write!(f, "Sending the CONNECT frame failed: {msg}"),
            Self::InvalidConnectHeader(name) => write!(
                f,
                "CONNECT header {name:?} holds a CR, LF or NUL, or a colon in its name"
            ),
            Self::TlsConfig(err) => write!(f, "TLS configuration error: {err:#}"),
            Self::ReconnectionLimit => write!(f, "Reconnection retry limit reached"),
        }
    }
}

impl std::error::Error for WStompConnectError {}

impl std::fmt::Display for WStompError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WsReceive(err) => write!(f, "WebSocket receive error: {}", err),
            Self::WsSend(err) => write!(f, "WebSocket send error: {}", err),
            Self::StompDecoding(err) => write!(f, "STOMP decoding error: {}", err),
            Self::StompEncoding(err) => write!(f, "STOMP encoding error: {}", err),
            Self::IncompleteStompFrame => {
                write!(f, "STOMP decoding warning: Dropped incomplete frame")
            }
            Self::WebsocketClosed(reason) => write!(
                f,
                "Websocket closed {}",
                reason
                    .as_ref()
                    .map(|r| r.description.clone().unwrap_or_default())
                    .unwrap_or_default()
            ),
            Self::WebsocketDropped(None) => write!(f, "Websocket dropped without a Close frame"),
            Self::WebsocketDropped(Some(err)) => {
                write!(f, "Websocket dropped without a Close frame: {err}")
            }
            Self::PingFailed(err) => write!(f, "Websocket ping failed: {err}"),
            Self::PingTimeout => write!(f, "Websocket ping timeout"),
        }
    }
}

impl std::error::Error for WStompError {}

#[cfg(test)]
mod tests {
    use super::{WStompError, WsProtocolError};

    #[test]
    fn only_errors_that_lose_one_frame_leave_the_connection_up() {
        for err in [
            WStompError::StompEncoding(anyhow::anyhow!("bad frame")),
            WStompError::StompDecoding(anyhow::anyhow!("bad frame")),
            WStompError::IncompleteStompFrame,
            WStompError::WsReceive(WsProtocolError::Overflow),
        ] {
            assert!(!err.is_fatal(), "{err}");
        }
        for err in [
            WStompError::WsReceive(WsProtocolError::BadOpCode),
            WStompError::WsSend(WsProtocolError::BadOpCode),
            WStompError::WebsocketClosed(None),
            WStompError::WebsocketDropped(None),
            WStompError::PingTimeout,
        ] {
            assert!(err.is_fatal(), "{err}");
        }
    }
}
