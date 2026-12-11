use actix_codec::Framed;
use actix_http::ws::{
    Codec, Frame as WsFrame, Item as WsItem, Message as WsMessage, ProtocolError,
};
use async_stomp::{Message, ToServer, client::ClientCodec};
use awc::BoxedSocket;
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::{
    select,
    sync::mpsc::{Receiver, Sender},
    time::MissedTickBehavior,
};
use tokio_util::codec::{Decoder, Encoder};

use crate::{WStompError, wstomp_event::WStompEvent};

/// How many pings in a row may go unanswered, with nothing else arriving
/// either, before the connection counts as dead. Two, so that one late pong
/// is not taken for a dead connection.
const MAX_UNANSWERED_PINGS: u32 = 2;

/// This is the internal task that manages the connection.
/// It multiplexes between:
/// 1. Receiving WebSocket messages (handling Pings, decoding STOMP)
/// 2. Receiving STOMP frames from your app (encoding, sending)
/// 3. Sending ping WebSocket frames every `ping_interval`, and ending the
///    connection when [`MAX_UNANSWERED_PINGS`] of them in a row get no answer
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

    // Set when a frame over the size limit was skipped: the rest of the
    // message it belonged to is skipped too.
    let mut skipping_message = false;

    loop {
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
                        if let Err(e) = ws_sink.send(WsMessage::Pong(bytes)).await {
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

                // After receiving data, try to decode STOMP frames
                if finished_reading {
                    match stomp_codec.decode(&mut read_buf) {
                        Ok(Some(stomp_frame)) => {
                            read_buf.clear();
                            // Decoded a STOMP frame, send it to the app
                            if stomp_tx.send(WStompEvent::Message(stomp_frame)).await.is_err() {
                                // Receiver was dropped, app is gone.
                                break;
                            }
                        }
                        Ok(None) => {
                            // Not enough data for a full STOMP frame, wait for more.
                            let _ = stomp_tx.send(WStompError::IncompleteStompFrame.into()).await;
                            break;
                        }
                        Err(e) => {
                            // STOMP decoding error
                            let _ = stomp_tx.send(WStompError::StompDecoding(e).into()).await;
                            break;
                        }
                    }
                }
            }

            // Received a STOMP frame from the application (client) to send
            Some(stomp_frame_to_send) = app_rx.recv() => {
                // Encode the STOMP frame
                match stomp_codec.encode(stomp_frame_to_send, &mut encode_buf) {
                    Ok(_) => {
                        // Send it as a WebSocket Binary message
                        if let Err(e) = ws_sink.send(WsMessage::Binary(encode_buf.clone().freeze())).await {
                            let _ = stomp_tx.send(WStompError::WsReceive(e).into()).await;
                            break;
                        }
                        encode_buf.clear();
                    }
                    Err(e) => {
                        // STOMP encoding error. Only this frame is lost, so the
                        // connection stays up; nothing of it may go out with the next.
                        encode_buf.clear();
                        let _ = stomp_tx.send(WStompError::StompEncoding(e).into()).await;
                    }
                }
            }

            _ = interval.tick() => {
                if unanswered_pings >= MAX_UNANSWERED_PINGS {
                    let _ = stomp_tx.send(WStompEvent::Error(WStompError::PingTimeout)).await;
                    break;
                }
                match ws_sink.send(WsMessage::Ping(Bytes::from_static(b"wstomp"))).await {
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
