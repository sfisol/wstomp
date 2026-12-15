//! The server side of a WebSocket connection, done by hand, so that a test
//! controls every byte the client gets.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

/// How long to wait for what should come at once. Well below the 20 s ping
/// interval, so an event within it comes from the handler noticing the
/// socket, not from a ping check.
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(4);

/// Reads the client's HTTP request, up to the blank line after its headers.
pub async fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buf = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        let read = stream.read(&mut buf).await.unwrap();
        assert!(read > 0, "client closed during the handshake");
        request.extend_from_slice(&buf[..read]);
    }
    String::from_utf8(request).unwrap()
}

/// Completes the server side of the WebSocket handshake.
pub async fn accept(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();

    let request = read_request(&mut stream).await;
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

/// Reads the next frame from the client (so masked): its first byte, with
/// the FIN bit and the opcode, and its unmasked payload.
pub async fn read_frame(server: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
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

/// Skips the client's frames up to its next whole binary message, which holds
/// STOMP, and returns its payload.
pub async fn read_stomp(server: &mut TcpStream) -> Vec<u8> {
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
