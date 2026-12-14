#![doc = pretty_readme::docify!("README.md", "https://docs.rs/wstomp/latest/wstomp/", "./")]
#![warn(missing_docs, missing_debug_implementations)]

mod config;
pub use config::{AuthTokenFn, NoReconnect, Reconnecting, WStompConfig, WStompConfigOpts};

mod client;
pub use client::{WStompClient, WStompReceiver, WStompSender};

mod connect;
pub use connect::{
    ReconnectControl, StompConnect, WStompReconnectHandle, connect, connect_with_pass,
    connect_with_token,
};

mod backoff;
mod stomp_handler;

#[cfg(feature = "rustls")]
mod connect_ssl;
#[cfg(feature = "rustls")]
pub use connect_ssl::{
    connect_ssl, connect_ssl_with_cert, connect_ssl_with_pass, connect_ssl_with_token,
};

pub mod wstomp_event;
pub use wstomp_event::{WStompConnectError, WStompError, WStompEvent};

/// The STOMP frame types and builders of [`async_stomp`], re-exported, such
/// as [`stomp::client::Subscriber`].
pub mod stomp {
    pub use async_stomp::*;
}
