use actix_http::Uri;
use anyhow::{Context, bail};
use awc::{Client, error::HttpError};
use log::info;
use rustls::{
    ClientConfig,
    crypto::{CryptoProvider, aws_lc_rs},
};
use std::sync::Arc;
use tokio_rustls::rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, TrustAnchor},
};

use crate::{WStompClient, WStompConfig, WStompConnectError};

/// Connect to STOMP server through SSL
pub async fn connect_ssl<U>(url: U) -> Result<WStompClient, WStompConnectError>
where
    Uri: TryFrom<U>,
    <Uri as TryFrom<U>>::Error: Into<HttpError>,
{
    WStompConfig::new(url).ssl().build_and_connect().await
}

/// Connect to STOMP server through SSL using authorization token.
///
/// Creates and builds the client automatically.
pub async fn connect_ssl_with_token<U>(
    url: U,
    auth_token: impl Into<String>,
) -> Result<WStompClient, WStompConnectError>
where
    Uri: TryFrom<U>,
    <Uri as TryFrom<U>>::Error: Into<HttpError>,
{
    WStompConfig::new(url)
        .ssl()
        .auth_token(auth_token)
        .build_and_connect()
        .await
}

/// Connect to STOMP server through SSL using password.
///
/// Creates and builds the client automatically.
pub async fn connect_ssl_with_pass<U>(
    url: U,
    login: String,
    passcode: String,
) -> Result<WStompClient, WStompConnectError>
where
    Uri: TryFrom<U>,
    <Uri as TryFrom<U>>::Error: Into<HttpError>,
{
    WStompConfig::new(url)
        .ssl()
        .login(login)
        .passcode(passcode)
        .build_and_connect()
        .await
}

/// Connect to STOMP server through SSL using certificate.
///
/// Creates and builds the client automatically.
pub async fn connect_ssl_with_cert<U>(
    url: U,
    cert_chain: Vec<CertificateDer<'static>>,
    key_der: PrivateKeyDer<'static>,
    ca_certs: Vec<CertificateDer<'static>>,
) -> Result<WStompClient, WStompConnectError>
where
    Uri: TryFrom<U>,
    <Uri as TryFrom<U>>::Error: Into<HttpError>,
{
    WStompConfig::new(url)
        .ssl()
        .cert(cert_chain)
        .key(key_der)
        .ca_certs(ca_certs)
        .build_and_connect()
        .await
}

// This creates ssl client which forces usage of http/1.1 for compatibility with various SockJS servers.
// Fails when the certificates or key given cannot be used, or only one of the
// client certificate and its key is.
pub(crate) fn create_ssl_client(
    cert_chain: Option<Vec<CertificateDer<'static>>>,
    key_der: Option<Arc<PrivateKeyDer<'static>>>,
    ca_certs: Option<Vec<CertificateDer<'static>>>,
) -> anyhow::Result<Client> {
    // 1. Create a root certificate store
    let mut root_store = RootCertStore::empty();
    if let Some(ca_certs) = ca_certs {
        for (index, cert) in ca_certs.into_iter().enumerate() {
            root_store
                .add(cert)
                .with_context(|| format!("CA certificate at index {index}"))?;
            info!("Successfully added CA certificate.");
        }
    } else {
        root_store.extend(
            webpki_roots::TLS_SERVER_ROOTS
                .iter()
                .cloned()
                .map(|ta| TrustAnchor {
                    subject: ta.subject,
                    subject_public_key_info: ta.subject_public_key_info,
                    name_constraints: ta.name_constraints,
                }),
        );
    }

    // 2. Create a rustls ClientConfig, with the crypto provider the app
    // installed for the process, or else aws-lc-rs, the rustls default.
    // Unlike the deprecated `ClientConfig::builder`, this neither installs a
    // provider for the whole process nor panics when rustls is built with two.
    let provider = CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(aws_lc_rs::default_provider()));
    let config_builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("the crypto provider cannot do TLS 1.2 or 1.3")?
        .with_root_certificates(root_store);

    let mut config = match (cert_chain, key_der) {
        (Some(cert), Some(key)) => config_builder
            .with_client_auth_cert(cert, key.clone_key())
            .context("the client certificate and key")?,
        (None, None) => config_builder.with_no_client_auth(),
        // Going on without client authentication would hide the mistake until
        // the server refuses the connection, or worse, accepts it.
        (Some(_), None) => bail!("a client certificate was given without its key"),
        (None, Some(_)) => bail!("a client key was given without its certificate"),
    };

    // // 3. IMPORTANT: Force HTTP/1.1 for ALPN
    config.alpn_protocols = vec![b"http/1.1".to_vec()];

    // // 4. Create an awc Connector with the custom rustls config
    let connector = awc::Connector::new().rustls_0_23(Arc::new(config));

    Ok(Client::builder().connector(connector).finish())
}

#[cfg(test)]
mod tests {
    use rustls::crypto::CryptoProvider;
    use std::sync::Arc;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

    use super::create_ssl_client;

    fn not_a_certificate() -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(b"not a certificate".to_vec())]
    }

    fn not_a_key() -> Arc<PrivateKeyDer<'static>> {
        Arc::new(PrivateKeyDer::Pkcs8(b"not a key".to_vec().into()))
    }

    #[test]
    fn leaves_the_process_crypto_provider_to_the_app() {
        create_ssl_client(None, None, None).unwrap();

        // Nothing else in this test binary installs one either.
        assert!(CryptoProvider::get_default().is_none());
    }

    #[test]
    fn a_ca_certificate_that_is_not_one_is_an_error() {
        let Err(err) = create_ssl_client(None, None, Some(not_a_certificate())) else {
            panic!("built a client");
        };
        assert!(format!("{err:#}").contains("CA certificate"), "{err:#}");
    }

    #[test]
    fn a_client_key_that_is_not_one_is_an_error() {
        let result = create_ssl_client(Some(not_a_certificate()), Some(not_a_key()), None);
        assert!(result.is_err());
    }

    #[test]
    fn a_client_certificate_or_key_alone_is_an_error() {
        assert!(create_ssl_client(Some(not_a_certificate()), None, None).is_err());
        assert!(create_ssl_client(None, Some(not_a_key()), None).is_err());
    }
}
