//! Connecting with a config: the CONNECT frame the client sends, and the
//! attempts that fail before a connection is up.

mod common;

use std::time::Duration;

use awc::error::{SendRequestError, WsClientError};
use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};
use wstomp::{ReconnectControl, WStompClient, WStompConfig, WStompConnectError};

use common::{EVENT_TIMEOUT, accept, read_request, read_stomp};

/// A listener on a free port, and a `ws://` URL of it.
async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    (listener, url)
}

/// Connects a client built from `config` to the server on `listener`, and
/// returns the CONNECT frame it sends.
async fn connect_frame(listener: &TcpListener, config: WStompConfig<String>) -> String {
    let (server, client) = tokio::join!(accept(listener), config.build_and_connect());
    // Kept until the frame is read: the handler would close the connection
    // without the client, and might not send the frame at all.
    let (_client, mut server) = (client.unwrap(), server);

    String::from_utf8(read_stomp(&mut server).await).unwrap()
}

/// The headers of a CONNECT frame, in order. CONNECT headers are not escaped,
/// so a value runs from the first colon to the end of its line.
fn parse_headers(frame: &str) -> Vec<(&str, &str)> {
    let head = frame
        .strip_suffix("\n\n\0")
        .unwrap_or_else(|| panic!("a body, or no end, in {frame:?}"));
    let mut lines = head.split('\n');
    assert_eq!(lines.next(), Some("CONNECT"), "{frame:?}");

    lines
        .map(|line| {
            line.split_once(':')
                .unwrap_or_else(|| panic!("no colon in {line:?} of {frame:?}"))
        })
        .collect()
}

/// The values of the headers named `name`, in order.
fn values<'a>(headers: &[(&str, &'a str)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(header, _)| *header == name)
        .map(|(_, value)| *value)
        .collect()
}

#[actix_rt::test]
async fn a_bare_config_sends_only_the_version_and_the_host() {
    let (listener, url) = listen().await;
    let authority = listener.local_addr().unwrap().to_string();

    let frame = connect_frame(&listener, WStompConfig::new(url)).await;

    assert_eq!(
        parse_headers(&frame),
        [("accept-version", "1.2"), ("host", authority.as_str())]
    );
}

#[actix_rt::test]
async fn a_token_goes_in_the_authorization_header() {
    let (listener, url) = listen().await;

    let frame = connect_frame(&listener, WStompConfig::new(url).auth_token("token-1234")).await;

    assert_eq!(
        values(&parse_headers(&frame), "Authorization"),
        ["token-1234"]
    );
}

#[actix_rt::test]
async fn a_token_function_that_gives_none_leaves_the_header_out() {
    let (listener, url) = listen().await;
    let config = WStompConfig::new(url).auth_token_fn(|| async { None });

    let frame = connect_frame(&listener, config).await;

    let authorization = values(&parse_headers(&frame), "Authorization");
    assert!(authorization.is_empty(), "{authorization:?}");
}

#[actix_rt::test]
async fn added_headers_reach_the_server_and_add_up() {
    let (listener, url) = listen().await;
    let header = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
    let config = WStompConfig::new(url)
        .add_headers(header("x-first", "1"))
        .add_headers(header("x-second", "2"));

    let frame = connect_frame(&listener, config).await;

    let headers = parse_headers(&frame);
    assert_eq!(values(&headers, "x-first"), ["1"]);
    assert_eq!(values(&headers, "x-second"), ["2"]);
}

#[actix_rt::test]
async fn credentials_reach_the_server_as_they_are() {
    let (listener, url) = listen().await;
    let config = WStompConfig::new(url)
        .login("DOMAIN\\user")
        .passcode("pa:ss\\word");

    let frame = connect_frame(&listener, config).await;

    // CONNECT headers are not escaped (STOMP 1.2, "Value Encoding").
    let headers = parse_headers(&frame);
    assert_eq!(values(&headers, "login"), ["DOMAIN\\user"]);
    assert_eq!(values(&headers, "passcode"), ["pa:ss\\word"]);
}

#[actix_rt::test]
async fn a_login_or_a_passcode_goes_out_without_the_other() {
    let (listener, url) = listen().await;
    let frame = connect_frame(&listener, WStompConfig::new(url).login("guest")).await;
    let headers = parse_headers(&frame);
    assert_eq!(values(&headers, "login"), ["guest"]);
    assert!(values(&headers, "passcode").is_empty(), "{headers:?}");

    let (listener, url) = listen().await;
    let frame = connect_frame(&listener, WStompConfig::new(url).passcode("secret")).await;
    let headers = parse_headers(&frame);
    assert_eq!(values(&headers, "passcode"), ["secret"]);
    assert!(values(&headers, "login").is_empty(), "{headers:?}");
}

#[actix_rt::test]
async fn a_connect_header_that_would_break_the_frame_is_refused_before_connecting() {
    let (listener, url) = listen().await;

    // Sent as it is, the token would end its line, and the rest would pass
    // for a header of its own.
    let config = WStompConfig::new(url).auth_token("token\nlogin:admin");
    let result = timeout(EVENT_TIMEOUT, config.build_and_connect())
        .await
        .expect("no result before the timeout");

    match result {
        Err(WStompConnectError::InvalidConnectHeader(name)) => assert_eq!(name, "Authorization"),
        Err(err) => panic!("{err}"),
        Ok(_) => panic!("connected"),
    }
    let accepted = timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(accepted.is_err(), "the client connected");
}

#[actix_rt::test]
async fn a_refused_upgrade_is_a_connect_error_with_its_status() {
    let (listener, url) = listen().await;

    let refuse = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_request(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        stream
    };
    let (_server, result) = tokio::join!(refuse, WStompConfig::new(url).build_and_connect());

    match &result {
        Err(
            err @ WStompConnectError::WsClientError(WsClientError::InvalidResponseStatus(status)),
        ) => {
            assert_eq!(status.as_u16(), 401);
            assert!(
                err.to_string()
                    .contains("server rejected upgrade with HTTP 401"),
                "{err}"
            );
        }
        Err(err) => panic!("{err}"),
        Ok(_) => panic!("connected"),
    }
}

#[actix_rt::test]
async fn a_url_that_does_not_parse_is_a_connect_error() {
    let once = WStompConfig::new("not a url").build_and_connect().await;
    assert!(
        matches!(
            once,
            Err(WStompConnectError::WsClientError(
                WsClientError::SendRequest(SendRequestError::Http(_))
            ))
        ),
        "{once:?}"
    );

    // Nor does a reconnect loop start.
    let looping = WStompConfig::new("not a url")
        .on_reconnect(|_| async { ReconnectControl::Stop })
        .build_and_connect();
    assert!(
        matches!(
            looping,
            Err(WStompConnectError::WsClientError(
                WsClientError::SendRequest(SendRequestError::Http(_))
            ))
        ),
        "{looping:?}"
    );
}

/// Whether a connection attempt failed for want of TLS support.
fn ssl_not_supported(result: &Result<WStompClient, WStompConnectError>) -> bool {
    use awc::error::ConnectError;

    matches!(
        result,
        Err(WStompConnectError::WsClientError(
            WsClientError::SendRequest(SendRequestError::Connect(ConnectError::SslIsNotSupported))
        ))
    )
}

#[cfg(feature = "rustls")]
#[actix_rt::test]
async fn a_wss_url_takes_tls_without_being_told() {
    // Nothing listens there, so the attempt fails, but only after TLS was
    // taken up for it.
    for url in ["wss://127.0.0.1:1/", "https://127.0.0.1:1/"] {
        let result = wstomp::connect(url).await;
        assert!(result.is_err(), "{url} connected");
        assert!(!ssl_not_supported(&result), "{url} found no TLS");
    }
}

#[cfg(not(feature = "rustls"))]
#[actix_rt::test]
async fn a_wss_url_needs_the_rustls_feature() {
    assert!(ssl_not_supported(
        &wstomp::connect("wss://127.0.0.1:1/").await
    ));
}

#[cfg(feature = "rustls")]
#[actix_rt::test]
async fn a_ca_certificate_that_is_not_one_is_a_connect_error() {
    use rustls::pki_types::CertificateDer;

    // Nothing listens there, so only an error before connecting passes.
    let config = WStompConfig::new("wss://127.0.0.1:1/".to_owned())
        .ssl()
        .ca_certs(vec![CertificateDer::from(b"not a certificate".to_vec())]);

    match config.build_and_connect().await {
        Err(err @ WStompConnectError::TlsConfig(_)) => {
            assert!(
                err.to_string().contains("CA certificate at index 0"),
                "{err}"
            )
        }
        Err(err) => panic!("{err}"),
        Ok(_) => panic!("connected"),
    }
}
