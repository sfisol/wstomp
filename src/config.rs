use std::{fmt, future::Future, pin::Pin, sync::Arc};

#[cfg(feature = "rustls")]
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// Closure type for dynamic auth token retrieval. Invoked on every
/// (re)connection attempt so the token can be refreshed out-of-band by the
/// application (e.g. via a background token-refresh task) without recreating
/// the wstomp client.
pub type AuthTokenFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>;

/// Largest WebSocket frame accepted by default, in bytes: the `awc` default.
const DEFAULT_MAX_FRAME_SIZE: usize = 64 * 1024;

/// Marker for a [`WStompConfig`] without a reconnection callback. In this
/// state [`WStompConfig::build_and_connect`] is a one-shot async method that
/// resolves to a [`crate::WStompClient`].
#[derive(Debug)]
pub struct NoReconnect;

/// Marker for a [`WStompConfig`] with a reconnection callback installed via
/// [`WStompConfig::on_reconnect`]. In this state
/// [`WStompConfig::build_and_connect`] spawns the reconnect loop and returns
/// a [`crate::WStompReconnectHandle`].
pub struct Reconnecting<F>(pub(crate) F);

impl<F> fmt::Debug for Reconnecting<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The callback is a closure, which has nothing to show.
        f.debug_tuple("Reconnecting").finish_non_exhaustive()
    }
}

/// The configuration of a connection: its URL, credentials, TLS, limits
/// and, with [`WStompConfig::on_reconnect`], how it reconnects. Start it
/// with [`WStompConfig::new`] and finish it with `build_and_connect`.
pub struct WStompConfig<U, R = NoReconnect> {
    pub(crate) url: U,
    pub(crate) opts: WStompConfigOpts,
    pub(crate) reconnect: R,
}

/// Options of a [`WStompConfig`], set with its builder methods and read with
/// [`WStompConfig::get_opts`]. Being `#[non_exhaustive]`, it cannot be built
/// with a struct literal outside this crate, so new options are no breaking
/// change.
#[derive(Clone)]
#[non_exhaustive]
pub struct WStompConfigOpts {
    /// Whether to connect with this crate's TLS client, see
    /// [`WStompConfig::ssl`]
    pub ssl: bool,
    /// Gives the `Authorization` header of the CONNECT frame, anew for every
    /// connection attempt
    pub auth_token: Option<AuthTokenFn>,
    /// The `login` header of the CONNECT frame
    pub login: Option<String>,
    /// The `passcode` header of the CONNECT frame
    pub passcode: Option<String>,
    /// The client certificate chain, for certificate authentication
    #[cfg(feature = "rustls")]
    pub cert_chain: Option<Vec<CertificateDer<'static>>>,
    /// The private key of the client certificate
    #[cfg(feature = "rustls")]
    pub key_der: Option<Arc<PrivateKeyDer<'static>>>,
    /// CA certificates to trust instead of the webpki roots
    #[cfg(feature = "rustls")]
    pub ca_certs: Option<Vec<CertificateDer<'static>>>,
    /// Extra headers of the CONNECT frame
    pub additional_headers: Vec<(String, String)>,
    /// The `awc` client to connect with, instead of one made here
    pub client: Option<awc::Client>,

    /// Seconds between WebSocket pings
    pub ping_interval: u64,
    /// Largest WebSocket frame accepted, in bytes
    pub max_frame_size: usize,
    /// Largest WebSocket message accepted, in bytes, whether in one frame or
    /// in several
    pub max_message_size: usize,

    /// Seconds to wait after the first failed reconnection attempt
    pub retry_initial_interval: u64,
    /// Longest wait between reconnection attempts, in seconds, before the
    /// random spread
    pub retry_max_interval: u64,
    /// What the wait is multiplied by after each failed attempt
    pub retry_multiplier: f64,
    /// Seconds after which reconnecting is given up, or `None` for never
    pub retry_max_elapsed_time: Option<u64>,
}

impl fmt::Debug for WStompConfigOpts {
    // Shows whether a secret is set, never the secret: the passcode, the
    // token, the private key, and the values of the extra headers, which
    // may carry credentials too.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn redacted<T>(secret: &Option<T>) -> Option<&'static str> {
            secret.as_ref().map(|_| "<redacted>")
        }
        let header_names: Vec<&str> = self
            .additional_headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();

        let mut debug = f.debug_struct("WStompConfigOpts");
        debug
            .field("ssl", &self.ssl)
            .field("auth_token", &redacted(&self.auth_token))
            .field("login", &self.login)
            .field("passcode", &redacted(&self.passcode));
        #[cfg(feature = "rustls")]
        {
            let count = |certs: &Vec<_>| format!("{} certificates", certs.len());
            debug
                .field("cert_chain", &self.cert_chain.as_ref().map(count))
                .field("key_der", &redacted(&self.key_der))
                .field("ca_certs", &self.ca_certs.as_ref().map(count));
        }
        debug
            .field("additional_headers", &header_names)
            .field("client", &self.client.as_ref().map(|_| "<awc::Client>"))
            .field("ping_interval", &self.ping_interval)
            .field("max_frame_size", &self.max_frame_size)
            .field("max_message_size", &self.max_message_size)
            .field("retry_initial_interval", &self.retry_initial_interval)
            .field("retry_max_interval", &self.retry_max_interval)
            .field("retry_multiplier", &self.retry_multiplier)
            .field("retry_max_elapsed_time", &self.retry_max_elapsed_time)
            .finish()
    }
}

impl<U: fmt::Debug, R: fmt::Debug> fmt::Debug for WStompConfig<U, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WStompConfig")
            .field("url", &self.url)
            .field("opts", &self.opts)
            .field("reconnect", &self.reconnect)
            .finish()
    }
}

impl Default for WStompConfigOpts {
    fn default() -> Self {
        Self {
            ssl: Default::default(),
            auth_token: Default::default(),
            login: Default::default(),
            passcode: Default::default(),
            #[cfg(feature = "rustls")]
            cert_chain: Default::default(),
            #[cfg(feature = "rustls")]
            key_der: Default::default(),
            #[cfg(feature = "rustls")]
            ca_certs: Default::default(),
            additional_headers: Default::default(),
            client: Default::default(),

            ping_interval: crate::client::DEFAULT_PING_INTERVAL.as_secs(),
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            max_message_size: crate::client::DEFAULT_MAX_MESSAGE_SIZE,

            retry_initial_interval: 3,
            retry_max_interval: 60,
            retry_multiplier: 1.2,
            retry_max_elapsed_time: None,
        }
    }
}

impl<U> WStompConfig<U, NoReconnect> {
    /// Starts the configuration of a connection to `url`, a `ws://` or
    /// `wss://` URL, with every option at its default.
    pub fn new(url: U) -> Self {
        Self {
            url,
            opts: WStompConfigOpts::default(),
            reconnect: NoReconnect,
        }
    }
}

impl<U, R> WStompConfig<U, R> {
    /// Get url to which this config is assigned to use.
    pub fn get_url(&self) -> &U {
        &self.url
    }

    /// Get options for this config.
    pub fn get_opts(&self) -> &WStompConfigOpts {
        &self.opts
    }

    /// De-couple url and options in this config.
    pub fn into_parts(self) -> (U, WStompConfigOpts) {
        (self.url, self.opts)
    }

    // Setters

    /// Enables TLS/SSL encryption for the connection.
    ///
    /// A `wss://` or `https://` URL turns it on by itself. The client then
    /// verifies the server against the webpki roots, or the certificates set
    /// with [`Self::ca_certs`], and speaks HTTP/1.1 only, as servers like
    /// SockJS need. Takes effect only with the `rustls` feature.
    pub fn ssl(mut self) -> Self {
        self.opts.ssl = true;
        self
    }

    /// Sets a static authentication token for the connection. The token is
    /// fixed for the lifetime of the client — use [Self::auth_token_fn] when
    /// the token needs to be refreshed between reconnects.
    pub fn auth_token(mut self, auth_token: impl Into<String>) -> Self {
        let token = auth_token.into();
        self.opts.auth_token = Some(Arc::new(move || {
            let token = token.clone();
            Box::pin(async move { Some(token) })
        }));
        self
    }

    /// Sets a dynamic authentication token provider. `f` is invoked on every
    /// (re)connection attempt, so returning a fresh token allows the app to
    /// refresh credentials without tearing down the wstomp client.
    ///
    /// Returning `None` from `f` omits the `Authorization` header entirely.
    pub fn auth_token_fn<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<String>> + Send + 'static,
    {
        self.opts.auth_token = Some(Arc::new(move || Box::pin(f())));
        self
    }

    /// Sets the `login` header for STOMP authentication.
    pub fn login(mut self, login: impl Into<String>) -> Self {
        self.opts.login = Some(login.into());
        self
    }

    /// Sets the `passcode` header for STOMP authentication.
    pub fn passcode(mut self, passcode: impl Into<String>) -> Self {
        self.opts.passcode = Some(passcode.into());
        self
    }

    /// Configures the TLS connection to authenticate via certificate.
    #[cfg(feature = "rustls")]
    pub fn cert(mut self, cert_chain: impl Into<Vec<CertificateDer<'static>>>) -> Self {
        self.opts.cert_chain = Some(cert_chain.into());
        self
    }

    /// Sets the private key of the client certificate set with
    /// [`Self::cert`], for certificate authentication. Set both, or neither.
    #[cfg(feature = "rustls")]
    pub fn key(mut self, key: impl Into<Arc<PrivateKeyDer<'static>>>) -> Self {
        self.opts.key_der = Some(key.into());
        self
    }

    /// Trusts these CA certificates when verifying the server, instead of
    /// the webpki roots.
    #[cfg(feature = "rustls")]
    pub fn ca_certs(mut self, ca_certs: impl Into<Vec<CertificateDer<'static>>>) -> Self {
        self.opts.ca_certs = Some(ca_certs.into());
        self
    }

    /// Appends a list of custom headers to the connection configuration.
    ///
    /// These headers will be included in the STOMP `CONNECT` frame.
    /// This method does not replace existing headers; it extends the list.
    pub fn add_headers(mut self, additional_headers: Vec<(String, String)>) -> Self {
        self.opts.additional_headers.extend(additional_headers);
        self
    }

    /// Sets a custom `awc::Client` instance.
    ///
    /// Use this if you need to provide a pre-configured HTTP client (e.g.,
    /// with custom timeouts, proxy settings, or connector configurations)
    /// instead of letting the library create a default one.
    pub fn client(mut self, client: awc::Client) -> Self {
        self.opts.client = Some(client);
        self
    }

    /// Sets how often, in seconds, a WebSocket ping is sent. Defaults to 20.
    ///
    /// When two pings in a row get no answer, and nothing else arrives either,
    /// the connection ends with [`crate::WStompError::PingTimeout`], so a
    /// connection that goes silent is noticed within two to three intervals.
    /// A frame that takes longer than two intervals to send ends it too, with
    /// [`crate::WStompError::WsSend`]. Pings wait behind the frames the client
    /// sends, so keep the interval well above the time the largest one takes
    /// to upload. Values below 1 count as 1, and values above 86 400 (a day)
    /// as a day.
    pub fn ping_interval(mut self, seconds: u64) -> Self {
        self.opts.ping_interval = seconds;
        self
    }

    /// Sets the largest WebSocket frame, in bytes, the client accepts.
    /// Defaults to 64 KiB, as in `awc`.
    ///
    /// A message in a larger frame is dropped and reported as
    /// [`crate::WStompError::WsReceive`] with `Overflow`, which does not end
    /// the connection. A message in several frames is held to this frame by
    /// frame, and as a whole to [`Self::max_message_size`].
    pub fn max_frame_size(mut self, bytes: usize) -> Self {
        self.opts.max_frame_size = bytes;
        self
    }

    /// Sets the largest WebSocket message, in bytes, the client accepts,
    /// whether it comes in one frame or in several. Defaults to 100 MiB, as
    /// async-stomp's own limit on a STOMP frame.
    ///
    /// A larger message is dropped whole and reported as
    /// [`crate::WStompError::WsReceive`] with `Overflow`, which does not end
    /// the connection. This bounds the memory a message takes, which
    /// [`Self::max_frame_size`] alone does not: a server may split a message
    /// into any number of frames.
    pub fn max_message_size(mut self, bytes: usize) -> Self {
        self.opts.max_message_size = bytes;
        self
    }

    /// When [`Self::on_reconnect`] is used to install a reconnection
    /// callback, sets the initial retry interval in seconds.
    ///
    /// Example: Start retrying after 3 seconds.
    pub fn retry_initial_interval(mut self, seconds: u64) -> Self {
        self.opts.retry_initial_interval = seconds;
        self
    }

    /// When [`Self::on_reconnect`] is used to install a reconnection
    /// callback, sets the maximum retry interval in seconds. Each wait is
    /// spread at random by up to half the interval either way, so that
    /// clients that lost the same server do not all come back at once.
    ///
    /// Example: Cap the interval at 30 seconds, so waits of 15 to 45.
    pub fn retry_max_interval(mut self, seconds: u64) -> Self {
        self.opts.retry_max_interval = seconds;
        self
    }

    /// When [`Self::on_reconnect`] is used to install a reconnection
    /// callback, sets the multiplier for the backoff.
    ///
    /// Example: 2.0 doubles the wait time after every failure.
    pub fn retry_multiplier(mut self, multiplier: f64) -> Self {
        self.opts.retry_multiplier = multiplier;
        self
    }

    /// When [`Self::on_reconnect`] is used to install a reconnection
    /// callback, sets a maximum total time to try reconnecting before giving
    /// up.
    ///
    /// Defaults to no limit if method not invoked.
    pub fn retry_max_elapsed_time(mut self, seconds: u64) -> Self {
        self.opts.retry_max_elapsed_time = Some(seconds);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::WStompConfig;

    #[test]
    fn debug_shows_no_secret() {
        let config = WStompConfig::new("wss://example.com/ws")
            .login("guest")
            .passcode("passcode-1234")
            .auth_token("token-1234")
            .add_headers(vec![("x-api-key".to_owned(), "header-1234".to_owned())]);
        #[cfg(feature = "rustls")]
        let config = config.key(tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(
            b"key-1234".to_vec().into(),
        ));

        let debug = format!("{config:?}");
        for secret in ["passcode-1234", "token-1234", "header-1234", "key-1234"] {
            assert!(!debug.contains(secret), "{secret} in {debug}");
        }
        // What is no secret still helps to debug.
        for shown in ["wss://example.com/ws", "guest", "x-api-key", "<redacted>"] {
            assert!(debug.contains(shown), "no {shown} in {debug}");
        }
    }
}
