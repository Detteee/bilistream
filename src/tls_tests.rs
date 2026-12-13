use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

const ROOT_CERTIFICATE: &[u8] = include_bytes!("../tests/fixtures/tls/ca.der");
const SERVER_CERTIFICATE: &[u8] = include_bytes!("../tests/fixtures/tls/localhost.der");
const PRIVATE_KEY: &[u8] = include_bytes!("../tests/fixtures/tls/localhost-key.der");

#[test]
fn crypto_provider_is_available_and_prefers_the_hybrid_group() {
    crate::install_crypto_provider();
    let provider = CryptoProvider::get_default().unwrap();
    assert_eq!(
        provider.kx_groups[0].name(),
        rustls::NamedGroup::X25519MLKEM768
    );

    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(ROOT_CERTIFICATE)).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::clone(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crate::install_crypto_provider();
    assert!(Arc::ptr_eq(
        config.crypto_provider(),
        CryptoProvider::get_default().unwrap()
    ));
}

#[tokio::test]
async fn http_and_websocket_negotiate_hybrid_and_classical_tls() {
    use rustls::crypto::aws_lc_rs::kx_group::{X25519, X25519MLKEM768};

    for group in [X25519MLKEM768, X25519] {
        assert_negotiated_group(group, false).await;
        assert_negotiated_group(group, true).await;
    }
}

async fn assert_negotiated_group(group: &'static dyn SupportedKxGroup, websocket: bool) {
    let provider = CryptoProvider {
        kx_groups: vec![group],
        ..rustls::crypto::aws_lc_rs::default_provider()
    };
    let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(SERVER_CERTIFICATE)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(PRIVATE_KEY.to_vec())),
        )
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "TLS client did not connect"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("TLS accept failed: {error}"),
            }
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut connection = rustls::ServerConnection::new(Arc::new(server_config)).unwrap();
        while connection.is_handshaking() {
            connection.complete_io(&mut socket).unwrap();
        }
        let negotiated = connection.negotiated_key_exchange_group().unwrap().name();
        let mut stream = rustls::StreamOwned::new(connection, socket);
        if websocket {
            let mut socket = tokio_tungstenite::tungstenite::accept(stream).unwrap();
            socket.close(None).unwrap();
        } else {
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 8192);
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            stream.flush().unwrap();
        }
        negotiated
    });

    crate::install_crypto_provider();
    let expected_group = group.name();
    if websocket {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(ROOT_CERTIFICATE)).unwrap();
        let client_config = rustls::ClientConfig::builder_with_provider(Arc::clone(
            CryptoProvider::get_default().unwrap(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let (mut socket, response) = tokio_tungstenite::connect_async_tls_with_config(
            format!("wss://localhost:{}/", address.port()),
            None,
            false,
            Some(tokio_tungstenite::Connector::Rustls(Arc::new(
                client_config,
            ))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 101);
        let _ = socket.close(None).await;
    } else {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .add_root_certificate(reqwest::Certificate::from_der(ROOT_CERTIFICATE).unwrap())
            .build()
            .unwrap();
        let response = client
            .get(format!("https://localhost:{}/", address.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "ok");
    }
    assert_eq!(server.await.unwrap(), expected_group);
}
