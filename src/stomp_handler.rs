use actix_codec::Framed;
use actix_http::ws::{
    CloseCode, Codec, Frame as WsFrame, Item as WsItem, Message as WsMessage, ProtocolError,
};
use async_stomp::{Message, ToServer, client::ClientCodec};
use awc::BoxedSocket;
use bytes::{Buf, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use std::{io, time::Duration};
use tokio::{
    select,
    sync::mpsc::{Receiver, Sender},
    time::{MissedTickBehavior, timeout},
};
use tokio_util::codec::{Decoder, Encoder};

use crate::{WStompError, wstomp_event::WStompEvent};

/// How many pings in a row may go unanswered, with nothing else arriving
/// either, before the connection counts as dead. Two, so that one late pong
/// is not taken for a dead connection.
const MAX_UNANSWERED_PINGS: u32 = 2;

type WsSink = SplitSink<Framed<BoxedSocket, Codec>, WsMessage>;

/// This is the internal task that manages the connection.
/// It multiplexes between:
/// 1. Receiving WebSocket messages (handling Pings, decoding STOMP), each of
///    at most `max_message_size` bytes
/// 2. Receiving STOMP frames from your app (encoding, sending)
/// 3. Sending ping WebSocket frames every `ping_interval`, and ending the
///    connection when [`MAX_UNANSWERED_PINGS`] of them in a row get no answer
/// 4. Closing the connection when the app drops its receiver
pub(crate) async fn stomp_handler_task(
    ws_framed: Framed<BoxedSocket, Codec>,
    mut app_rx: Receiver<Message<ToServer>>,
    stomp_tx: Sender<WStompEvent>,
    ping_interval: Duration,
    max_message_size: usize,
) {
    let (mut ws_sink, mut ws_stream) = ws_framed.split();
    // The codec sees only whole WebSocket messages, already in memory and held
    // to `max_message_size`, so its own bound on a frame still growing guards
    // nothing: an unfinished frame is `IncompleteStompFrame` whatever its size.
    let mut stomp_codec = ClientCodec::with_max_frame_size(usize::MAX);
    let mut read_buf = BytesMut::new();
    let mut encode_buf = BytesMut::new();

    let mut interval = actix_rt::time::interval(ping_interval);
    // After a stall, the missed ticks must not fire back to back: each would
    // count a ping as unanswered before the server had time to answer it.
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

    // Pings sent since the last frame from the server. Any frame is a sign of
    // life, not only a pong: a busy server may answer pings late, but it is
    // plainly still there. Pings are counted rather than time measured, so a
    // stall of this task, e.g. while the app does not take its events, is not
    // taken for silence of the server.
    let mut unanswered_pings = 0;

    // A send blocks while the server reads nothing, and the ping check waits
    // for it, so the send gets as long as the server may stay silent.
    let send_limit = ping_interval * MAX_UNANSWERED_PINGS;

    // Set when a message is dropped, for a frame over the frame size limit or
    // for growing past `max_message_size`: the rest of it is skipped too.
    let mut skipping_message = false;

    loop {
        // Nobody hears of this connection any more.
        if stomp_tx.is_closed() {
            let close = WsMessage::Close(Some(CloseCode::Normal.into()));
            let _ = send_ws(&mut ws_sink, close, send_limit).await;
            break;
        }

        select! {
            // Received a message from the WebSocket server. The end of the
            // stream and a receive error must be matched here: a pattern that
            // fails to match only disables the branch until the next loop, and
            // the loss would surface at the ping check, up to two intervals later.
            ws_frame = ws_stream.next() => {
                unanswered_pings = 0;
                let ws_frame = match ws_frame {
                    Some(Ok(ws_frame)) => ws_frame,
                    // The codec has skipped the frame, so the connection goes on.
                    Some(Err(ProtocolError::Overflow)) => {
                        read_buf.clear();
                        skipping_message = true;
                        let _ = stomp_tx.send(WStompError::WsReceive(ProtocolError::Overflow).into()).await;
                        continue;
                    }
                    // The rest of a message whose first fragment was over the size limit.
                    Some(Err(ProtocolError::ContinuationNotStarted)) if skipping_message => continue,
                    Some(Err(ProtocolError::Io(err))) => {
                        let _ = stomp_tx.send(WStompError::WebsocketDropped(Some(err)).into()).await;
                        break;
                    }
                    Some(Err(e)) => {
                        let _ = stomp_tx.send(WStompError::WsReceive(e).into()).await;
                        break;
                    }
                    None => {
                        let _ = stomp_tx.send(WStompError::WebsocketDropped(None).into()).await;
                        break;
                    }
                };
                // A data frame is a piece of a message: its first, its last,
                // or the whole of it.
                let (starts, piece, ends) = match ws_frame {
                    WsFrame::Text(bytes) | WsFrame::Binary(bytes) => (true, bytes, true),
                    WsFrame::Continuation(WsItem::FirstText(bytes) | WsItem::FirstBinary(bytes)) => {
                        (true, bytes, false)
                    }
                    WsFrame::Continuation(WsItem::Continue(bytes)) => (false, bytes, false),
                    WsFrame::Continuation(WsItem::Last(bytes)) => (false, bytes, true),
                    WsFrame::Ping(bytes) => {
                        if let Err(e) = send_ws(&mut ws_sink, WsMessage::Pong(bytes), send_limit).await {
                            let _ = stomp_tx.send(WStompError::WsSend(e).into()).await;
                            break;
                        }
                        continue;
                    }
                    WsFrame::Close(reason) => {
                        // A Close must be answered with one (RFC 6455, 5.5.1),
                        // which echoes the code.
                        let _ = send_ws(&mut ws_sink, WsMessage::Close(reason.clone()), send_limit).await;
                        let _ = stomp_tx.send(WStompEvent::Error(WStompError::WebsocketClosed(reason))).await;
                        break;
                    }
                    // Counted as a sign of life above, like every other frame.
                    WsFrame::Pong(_) => continue,
                };

                if starts {
                    read_buf.clear();
                    skipping_message = false;
                }
                if !skipping_message {
                    // However small its frames, a message may come in any
                    // number of them, so its size is held to the limit here.
                    if read_buf.len() + piece.len() > max_message_size {
                        read_buf.clear();
                        skipping_message = true;
                        let _ = stomp_tx.send(WStompError::WsReceive(ProtocolError::Overflow).into()).await;
                    } else {
                        read_buf.extend_from_slice(&piece);
                    }
                }
                if ends {
                    let dropped = std::mem::replace(&mut skipping_message, false);
                    if !dropped {
                        deliver_frames(&mut stomp_codec, &mut read_buf, &stomp_tx).await;
                    }
                }
            }

            // Received a STOMP frame from the application (client) to send
            Some(stomp_frame_to_send) = app_rx.recv() => {
                // Encode the STOMP frame
                match encode_frame(&mut stomp_codec, stomp_frame_to_send, &mut encode_buf) {
                    Ok(_) => {
                        // Send it as a WebSocket Binary message
                        let message = WsMessage::Binary(encode_buf.split().freeze());
                        if let Err(e) = send_ws(&mut ws_sink, message, send_limit).await {
                            let _ = stomp_tx.send(WStompError::WsSend(e).into()).await;
                            break;
                        }
                    }
                    Err(e) => {
                        // STOMP encoding error. Only this frame is lost, so the
                        // connection stays up; nothing of it may go out with the next.
                        encode_buf.clear();
                        let _ = stomp_tx.send(WStompError::StompEncoding(e).into()).await;
                    }
                }
            }

            // The app dropped its receiver: the check at the top of the loop
            // closes the connection.
            _ = stomp_tx.closed() => {}

            _ = interval.tick() => {
                if unanswered_pings >= MAX_UNANSWERED_PINGS {
                    let _ = stomp_tx.send(WStompEvent::Error(WStompError::PingTimeout)).await;
                    break;
                }
                match send_ws(&mut ws_sink, WsMessage::Ping(Bytes::from_static(b"wstomp")), send_limit).await {
                    Ok(_) => unanswered_pings += 1,
                    Err(err) => {
                        let _ = stomp_tx.send(WStompEvent::Error(WStompError::PingFailed(err.into()))).await;
                        break;
                    }
                }
            }

            // 3. Both streams closed, exit loop
            else => break,
        }
    }
}

/// Sends a WebSocket message, giving up after `limit` with a `TimedOut` I/O
/// error: a server that takes so long to read one frame is as good as gone.
async fn send_ws(
    ws_sink: &mut WsSink,
    message: WsMessage,
    limit: Duration,
) -> Result<(), ProtocolError> {
    match timeout(limit, ws_sink.send(message)).await {
        Ok(result) => result,
        Err(_) => Err(ProtocolError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "sending took longer than two ping intervals",
        ))),
    }
}

/// Encodes a frame for the server, but refuses a CONNECT frame with a header
/// that cannot go out as it is (see [`invalid_connect_header`]).
fn encode_frame(
    stomp_codec: &mut ClientCodec,
    message: Message<ToServer>,
    encode_buf: &mut BytesMut,
) -> anyhow::Result<()> {
    if let Some(name) = invalid_connect_header(&message) {
        anyhow::bail!("CONNECT header {name:?} holds a CR, LF or NUL, or a colon in its name");
    }
    stomp_codec.encode(message, encode_buf)
}

/// Names the first header of a CONNECT frame that cannot go out as it is.
///
/// CONNECT headers are sent unescaped, as STOMP 1.2 keeps them for STOMP 1.0.
/// A CR or LF in one would end it early, and pass what follows for headers or
/// even frames of the sender's making; a NUL ends the frame for some servers;
/// and a colon in a name would move where its value starts. Only the name is
/// returned, as the value may be a secret.
pub(crate) fn invalid_connect_header(message: &Message<ToServer>) -> Option<String> {
    // No `..`: a field added to CONNECT must be checked here too.
    let ToServer::Connect {
        accept_version,
        host,
        login,
        passcode,
        heartbeat: _,
    } = &message.content
    else {
        return None;
    };
    let breaks_frame = |bytes: &[u8]| bytes.iter().any(|b| matches!(b, b'\r' | b'\n' | b'\0'));

    let fields = [
        ("accept-version", Some(accept_version)),
        ("host", Some(host)),
        ("login", login.as_ref()),
        ("passcode", passcode.as_ref()),
    ];
    let field = fields
        .into_iter()
        .find(|(_, value)| value.is_some_and(|value| breaks_frame(value.as_bytes())))
        .map(|(name, _)| name.to_owned());

    field.or_else(|| {
        message
            .extra_headers
            .iter()
            .find(|(name, value)| name.contains(&b':') || breaks_frame(name) || breaks_frame(value))
            .map(|(name, _)| String::from_utf8_lossy(name).into_owned())
    })
}

/// Hands the app every STOMP frame of the whole WebSocket message in
/// `read_buf`, which is empty afterwards. A WebSocket message stands on its
/// own, so nothing in one, however malformed, ends the connection.
async fn deliver_frames(
    stomp_codec: &mut ClientCodec,
    read_buf: &mut BytesMut,
    stomp_tx: &Sender<WStompEvent>,
) {
    loop {
        // STOMP allows EOLs between frames, and a server sends one alone as a
        // heart-beat.
        let eols = read_buf
            .iter()
            .take_while(|&&byte| matches!(byte, b'\r' | b'\n'))
            .count();
        read_buf.advance(eols);
        if read_buf.is_empty() {
            return;
        }

        let unread = read_buf.len();
        match stomp_codec.decode(read_buf) {
            Ok(Some(stomp_frame)) => {
                if stomp_tx
                    .send(WStompEvent::Message(stomp_frame))
                    .await
                    .is_err()
                {
                    // The app is gone, so the handler closes the connection.
                    read_buf.clear();
                    return;
                }
            }
            Ok(None) => {
                // The message ended inside a STOMP frame. Only that frame is
                // lost, so the connection stays up.
                read_buf.clear();
                let _ = stomp_tx
                    .send(WStompError::IncompleteStompFrame.into())
                    .await;
                return;
            }
            Err(e) => {
                // A frame that parsed but makes no sense has been consumed, so
                // the frames after it are still in step. After one that did
                // not parse, where the next one starts is anybody's guess, so
                // the rest of the message goes.
                if read_buf.len() == unread {
                    read_buf.clear();
                }
                let _ = stomp_tx.send(WStompError::StompDecoding(e).into()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use async_stomp::{Message, ToServer, client::Connector};

    use super::invalid_connect_header;

    fn connect(login: &str, headers: &[(&str, &str)]) -> Message<ToServer> {
        let headers = headers
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        Connector::builder()
            .server("127.0.0.1:61613")
            .virtualhost("/")
            .login(login.to_owned())
            .headers(headers)
            .msg()
    }

    #[test]
    fn names_a_connect_header_that_would_break_the_frame() {
        for (message, name) in [
            (connect("guest\npasscode:guest", &[]), "login"),
            (connect("guest\r", &[]), "login"),
            (connect("guest\0", &[]), "login"),
            (
                connect("guest", &[("Authorization", "token\n")]),
                "Authorization",
            ),
            (
                connect("guest", &[("x-id\nlogin:admin", "1")]),
                "x-id\nlogin:admin",
            ),
            (
                connect("guest", &[("passcode:guest", "1")]),
                "passcode:guest",
            ),
        ] {
            assert_eq!(invalid_connect_header(&message).as_deref(), Some(name));
        }
    }

    #[test]
    fn leaves_colons_and_backslashes_in_connect_values() {
        let message = connect("DOMAIN\\user", &[("Authorization", "Bearer a:b\\c")]);
        assert_eq!(invalid_connect_header(&message), None);
    }

    #[test]
    fn leaves_other_frames_to_the_codec_which_escapes_them() {
        let message = ToServer::Send {
            destination: "/q\n".to_owned(),
            transaction: None,
            headers: Some(vec![("x:y\n".to_owned(), "a\r\nb".to_owned())]),
            body: Some(b"\0".to_vec()),
        };
        assert_eq!(invalid_connect_header(&message.into()), None);
    }
}
