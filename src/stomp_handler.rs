use actix_codec::Framed;
use actix_http::ws::{
    CloseCode, Codec, Frame as WsFrame, Item as WsItem, Message as WsMessage, ProtocolError,
};
use async_stomp::{Message, ToServer, client::ClientCodec};
use awc::BoxedSocket;
use bytes::{Buf, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use std::{io, ops::ControlFlow, time::Duration};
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
/// 1. Receiving WebSocket messages (handling Pings, decoding STOMP)
/// 2. Receiving STOMP frames from your app (encoding, sending)
/// 3. Sending ping WebSocket frames every `ping_interval`, and ending the
///    connection when [`MAX_UNANSWERED_PINGS`] of them in a row get no answer
/// 4. Closing the connection when the app drops its receiver
pub(crate) async fn stomp_handler_task(
    ws_framed: Framed<BoxedSocket, Codec>,
    mut app_rx: Receiver<Message<ToServer>>,
    stomp_tx: Sender<WStompEvent>,
    ping_interval: Duration,
) {
    let (mut ws_sink, mut ws_stream) = ws_framed.split();
    let mut stomp_codec = ClientCodec;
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

    // Set when a frame over the size limit was skipped: the rest of the
    // message it belonged to is skipped too.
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
                let mut finished_reading = false;
                match ws_frame {
                    WsFrame::Ping(bytes) => {
                        if let Err(e) = send_ws(&mut ws_sink, WsMessage::Pong(bytes), send_limit).await {
                            let _ = stomp_tx.send(WStompError::WsSend(e).into()).await;
                            break;
                        }
                    }
                    WsFrame::Text(bytes) | WsFrame::Binary(bytes) => {
                        skipping_message = false;
                        read_buf.extend_from_slice(&bytes);
                        finished_reading = true;
                    }
                    WsFrame::Close(reason) => {
                        // A Close must be answered with one (RFC 6455, 5.5.1),
                        // which echoes the code.
                        let _ = send_ws(&mut ws_sink, WsMessage::Close(reason.clone()), send_limit).await;
                        let _ = stomp_tx.send(WStompEvent::Error(WStompError::WebsocketClosed(reason))).await;
                        break;
                    }
                    // Counted as a sign of life above, like every other frame.
                    WsFrame::Pong(_) => {}
                    WsFrame::Continuation(item) => {
                        match item {
                            WsItem::FirstText(bytes) | WsItem::FirstBinary(bytes) => {
                                skipping_message = false;
                                read_buf.clear();
                                read_buf.extend_from_slice(&bytes);
                            },
                            WsItem::Continue(bytes) => {
                                if !skipping_message {
                                    read_buf.extend_from_slice(&bytes);
                                }
                            },
                            WsItem::Last(bytes) => {
                                if skipping_message {
                                    skipping_message = false;
                                } else {
                                    read_buf.extend_from_slice(&bytes);
                                    finished_reading = true;
                                }
                            },
                        }
                    }
                }

                if finished_reading
                    && deliver_frames(&mut stomp_codec, &mut read_buf, &stomp_tx).await.is_break()
                {
                    break;
                }
            }

            // Received a STOMP frame from the application (client) to send
            Some(stomp_frame_to_send) = app_rx.recv() => {
                // Encode the STOMP frame
                match stomp_codec.encode(stomp_frame_to_send, &mut encode_buf) {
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

/// Hands the app every STOMP frame of the whole WebSocket message in
/// `read_buf`, which is empty afterwards. Breaks when the connection must end.
async fn deliver_frames(
    stomp_codec: &mut ClientCodec,
    read_buf: &mut BytesMut,
    stomp_tx: &Sender<WStompEvent>,
) -> ControlFlow<()> {
    loop {
        // STOMP allows EOLs between frames, and a server sends one alone as a
        // heart-beat.
        let eols = read_buf
            .iter()
            .take_while(|&&byte| matches!(byte, b'\r' | b'\n'))
            .count();
        read_buf.advance(eols);
        if read_buf.is_empty() {
            return ControlFlow::Continue(());
        }

        match stomp_codec.decode(read_buf) {
            Ok(Some(stomp_frame)) => {
                if stomp_tx
                    .send(WStompEvent::Message(stomp_frame))
                    .await
                    .is_err()
                {
                    // The app is gone, so the handler closes the connection.
                    read_buf.clear();
                    return ControlFlow::Continue(());
                }
            }
            Ok(None) => {
                // The message ended inside a STOMP frame. Only that frame is
                // lost, so the connection stays up.
                read_buf.clear();
                let _ = stomp_tx
                    .send(WStompError::IncompleteStompFrame.into())
                    .await;
                return ControlFlow::Continue(());
            }
            Err(e) => {
                let _ = stomp_tx.send(WStompError::StompDecoding(e).into()).await;
                return ControlFlow::Break(());
            }
        }
    }
}
