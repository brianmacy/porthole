//! QUIC settings for both sides: a hybrid post-quantum key exchange and post-quantum keys, nothing else.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use proto::Lane;
use quinn::{
    TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
    client::{
        Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{
        CryptoProvider, SupportedKxGroup,
        aws_lc_rs::{self, cipher_suite, kx_group},
        verify_tls13_signature,
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        NoServerSessionStorage,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    version::TLS13,
};
use serde::Deserialize;

use crate::{Identity, Keys, window::WithRoom};

/// The name in the host's certificate. Only the key matters.
pub const HOST_NAME: &str = "remote-desktop-host";
/// The viewer closes the connection with this code when its user has left for good.
pub const LEFT: u8 = 2;
/// The host closes the connection with this code when another viewer takes its place.
pub const REPLACED: u8 = 1;
/// The host closes the connection with this code when somebody has logged in at the login page. The next connection shows
/// their desktop.
pub const LOGGED_IN: u8 = 3;
/// The host closes the connection with this code, after a goodbye, when the viewer needs a [`Code`](crate::Code) that it has
/// not shown or that does not work.
pub const NEEDS_CODE: u8 = 4;
/// The version of the messages with which each name of TLS began, and the newest version that a viewer may say with it. Both sides
/// use the first name that both know, so that each can be updated first.
pub const PROTOCOLS: [(u16, u16, &[u8]); 4] = [
    (proto::WITH_FULL, proto::VERSION, b"rdd/4"),
    (proto::WITH_VIDEO, proto::WITH_FULL - 1, b"rdd/3"),
    (proto::WITH_LANES, proto::WITH_VIDEO - 1, b"rdd/2"),
    (0, proto::WITH_LANES - 1, b"rdd/1"),
];

/// For a side that knows no newer one than `version`.
fn protocols(version: u16) -> Vec<Vec<u8>> {
    let known = PROTOCOLS.iter().filter(|(since, ..)| *since <= version);
    known.map(|(.., name)| name.to_vec()).collect()
}

/// QUIC settings that depend on the network.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transport {
    /// QUIC packets this big fit Tailscale's 1280-byte MTU over IPv4.
    mtu: u16,
    /// How long without an answer until the connection counts as lost.
    idle_timeout_ms: u32,
}

impl Transport {
    fn config(&self) -> Arc<TransportConfig> {
        let mut config = TransportConfig::default();
        config
            .initial_mtu(self.mtu)
            // Or heavy loss makes quinn use smaller packets for good.
            .min_mtu(self.mtu)
            .mtu_discovery_config(None)
            .congestion_controller_factory(Arc::new(WithRoom::default()))
            .max_idle_timeout(Some(quinn::VarInt::from_u32(self.idle_timeout_ms).into()))
            .keep_alive_interval(Some(Duration::from_secs(1)))
            // The viewer opens the only one.
            .max_concurrent_bidi_streams(1_u8.into())
            // One for each [`proto::Lane`], but the main one goes with the hello.
            .max_concurrent_uni_streams((Lane::ALL.len() as u8 - 1).into())
            .datagram_receive_buffer_size(None);
        Arc::new(config)
    }
}

/// The only key exchange both sides use, half classical and half post-quantum.
const POST_QUANTUM: &dyn SupportedKxGroup = kx_group::X25519MLKEM768;
/// The only kind of key both sides accept.
const SIGNATURE: SignatureScheme = SignatureScheme::ML_DSA_65;

fn provider(key_exchange: &'static dyn SupportedKxGroup) -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        cipher_suites: vec![
            cipher_suite::TLS13_AES_256_GCM_SHA384,
            cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
            // QUIC's first packets need it, so rustls insists. The host picks the first one above.
            cipher_suite::TLS13_AES_128_GCM_SHA256,
        ],
        kx_groups: vec![key_exchange],
        ..aws_lc_rs::default_provider()
    })
}

/// Lets in whoever proves that they hold the post-quantum key of their certificate, or only `expected`. Nothing else in
/// a certificate matters: there are no authorities, and both sides remember each other's [`Identity`].
#[derive(Debug)]
struct Proof {
    expected: Option<Identity>,
    provider: Arc<CryptoProvider>,
}

impl Proof {
    fn check(&self, certificate: &CertificateDer<'_>) -> Result<(), Error> {
        let other = |expected| expected != Identity::of(certificate);
        if self.expected.is_some_and(other) {
            return Err(CertificateError::UnknownIssuer.into());
        }
        Ok(())
    }

    fn verify(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        if signature.scheme != SIGNATURE {
            return Err(CertificateError::BadSignature.into());
        }
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }
}

/// TLS 1.2 is switched off.
fn no_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::General("only TLS 1.3 is supported".to_owned()))
}

impl ServerCertVerifier for Proof {
    fn verify_server_cert(
        &self,
        host: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(host).map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        host: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.verify(message, host, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SIGNATURE]
    }
}

impl ClientCertVerifier for Proof {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        viewer: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(viewer).map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        viewer: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.verify(message, viewer, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SIGNATURE]
    }
}

fn host_tls(keys: Keys) -> Result<ServerConfig> {
    let provider = provider(POST_QUANTUM);
    let viewers = Arc::new(Proof {
        expected: None,
        provider: provider.clone(),
    });
    let mut tls = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(viewers)
        .with_single_cert(vec![keys.own], keys.private)?;
    tls.alpn_protocols = protocols(proto::VERSION);
    // Every connection proves both keys again.
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    tls.ignore_client_order = true;
    Ok(tls)
}

/// For the host's endpoint. It lets every viewer in that has a key, so check its [`Identity`].
pub fn host_config(keys: Keys, transport: &Transport) -> Result<quinn::ServerConfig> {
    let tls = QuicServerConfig::try_from(host_tls(keys)?)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls));
    config.transport_config(transport.config());
    Ok(config)
}

fn viewer_tls(
    keys: &Keys,
    expected: Option<Identity>,
    provider: Arc<CryptoProvider>,
) -> Result<ClientConfig> {
    let host = Arc::new(Proof {
        expected,
        provider: provider.clone(),
    });
    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        // Not weaker than authorities here: `Proof` knows exactly which key it wants.
        .dangerous()
        .with_custom_certificate_verifier(host)
        .with_client_auth_cert(vec![keys.own.clone()], keys.private.clone_key())?;
    tls.alpn_protocols = protocols(proto::VERSION);
    tls.resumption = Resumption::disabled();
    Ok(tls)
}

/// For connecting to the `expected` host. `None` accepts any host that has a key, only to learn its [`Identity`].
pub fn viewer_config(
    keys: &Keys,
    expected: Option<Identity>,
    transport: &Transport,
) -> Result<quinn::ClientConfig> {
    configure(
        viewer_tls(keys, expected, provider(POST_QUANTUM))?,
        transport,
    )
}

/// The same, but as a viewer that only knows this `version` of the messages, to check that they still work together.
pub fn older_viewer_config(
    version: u16,
    keys: &Keys,
    expected: Option<Identity>,
    transport: &Transport,
) -> Result<quinn::ClientConfig> {
    let mut tls = viewer_tls(keys, expected, provider(POST_QUANTUM))?;
    tls.alpn_protocols = protocols(version);
    configure(tls, transport)
}

fn configure(tls: ClientConfig, transport: &Transport) -> Result<quinn::ClientConfig> {
    let tls = QuicClientConfig::try_from(tls)?;
    let mut config = quinn::ClientConfig::new(Arc::new(tls));
    config.transport_config(transport.config());
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use quinn::Endpoint;
    use rustls::{
        CipherSuite, NamedGroup,
        quic::{ClientConnection, Connection, KeyChange, ServerConnection, Space, Version},
    };

    use super::*;
    use crate::Side;

    const TRANSPORT: Transport = Transport {
        mtu: 1252,
        idle_timeout_ms: 5000,
    };

    /// Keys of both sides.
    struct Folder(PathBuf);

    impl Folder {
        fn new(test: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("mux-{}-{test}", std::process::id()));
            Self(folder)
        }

        fn keys(&self, side: Side) -> Keys {
            Keys::open(&self.0, side).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn keys_are_private_and_never_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("private");
        let identity = folder.keys(Side::Host).identity();
        assert_ne!(folder.keys(Side::Viewer).identity(), identity);
        let mode = |name| {
            let file = fs::metadata(folder.0.join(name)).unwrap();
            file.permissions().mode() & 0o777
        };
        assert_eq!(mode("host.key"), 0o600);
        assert_eq!(mode("viewer.key"), 0o600);
        assert_eq!(folder.keys(Side::Host).identity(), identity);
        // A lost half is an error, not a reason for a new key.
        fs::remove_file(folder.0.join("host.pem")).unwrap();
        assert!(Keys::open(&folder.0, Side::Host).is_err());
    }

    /// Runs the handshake and checks what both sides agreed on.
    #[test]
    fn sessions_use_the_hybrid_exchange_and_a_256_bit_cipher() {
        let folder = Folder::new("cipher");
        let host = Arc::new(host_tls(folder.keys(Side::Host)).unwrap());
        // Even a viewer that would rather use the 128-bit one gets the host's choice.
        let mut provider = CryptoProvider::clone(&provider(POST_QUANTUM));
        provider.cipher_suites.reverse();
        let viewer = viewer_tls(&folder.keys(Side::Viewer), None, provider.into()).unwrap();

        let name = HOST_NAME.try_into().unwrap();
        let mut viewer: Connection =
            ClientConnection::new(Arc::new(viewer), Version::V1, name, Vec::new())
                .unwrap()
                .into();
        let mut host: Connection = ServerConnection::new(host, Version::V1, Vec::new())
            .unwrap()
            .into();
        // Hand each side's messages to the other, stage by stage.
        let pass_on = |from: &mut Connection, to: &mut Connection, stage: &mut Space| {
            loop {
                let mut message = Vec::new();
                let change = from.write_hs(&mut message);
                if !message.is_empty() {
                    to.read_hs_in_space(&message, *stage).unwrap();
                }
                *stage = match change {
                    Some(KeyChange::Handshake { .. }) => Space::Handshake,
                    Some(KeyChange::OneRtt { .. }) => Space::ApplicationData,
                    None => return,
                };
            }
        };
        let (mut viewer_stage, mut host_stage) = (Space::Initial, Space::Initial);
        while viewer.is_handshaking() || host.is_handshaking() {
            pass_on(&mut viewer, &mut host, &mut viewer_stage);
            pass_on(&mut host, &mut viewer, &mut host_stage);
        }
        for side in [&viewer, &host] {
            let suite = side.negotiated_cipher_suite().unwrap().suite();
            assert_eq!(suite, CipherSuite::TLS13_AES_256_GCM_SHA384);
            let group = side.negotiated_key_exchange_group().unwrap().name();
            assert_eq!(group, NamedGroup::X25519MLKEM768);
        }
    }

    /// Connects over this Mac's own network. Returns who the viewer is for the host, or why it was refused.
    async fn outcome(host: Keys, viewer: ClientConfig) -> Result<Identity> {
        let host = host_config(host, &TRANSPORT)?;
        let host = Endpoint::server(host, ([127, 0, 0, 1], 0).into())?;
        let address = host.local_addr()?;
        let accepted = tokio::spawn(async move {
            let incoming = host.accept().await.expect("the endpoint is open");
            let connection = incoming.await?;
            connection.accept_bi().await?;
            Identity::of_peer(&connection)
        });
        let mut endpoint = Endpoint::client(([127, 0, 0, 1], 0).into())?;
        endpoint.set_default_client_config(configure(viewer, &TRANSPORT)?);
        let connection = endpoint.connect(address, HOST_NAME)?.await?;
        let (mut send, _receive) = connection.open_bi().await?;
        crate::write(
            &mut send,
            &proto::FromViewer::Shown {
                sequence: 0,
                speed: 0,
            },
        )
        .await?;
        accepted.await?
    }

    /// Both ends of a connection between these two.
    async fn connect(host: Keys, viewer: &Keys) -> (quinn::Connection, quinn::Connection) {
        let any = ([127, 0, 0, 1], 0).into();
        let host = Endpoint::server(host_config(host, &TRANSPORT).unwrap(), any).unwrap();
        let mut endpoint = Endpoint::client(any).unwrap();
        endpoint.set_default_client_config(viewer_config(viewer, None, &TRANSPORT).unwrap());
        let connecting = endpoint
            .connect(host.local_addr().unwrap(), HOST_NAME)
            .unwrap();
        let accept = async { host.accept().await.unwrap().await.unwrap() };
        let (viewer, host) = tokio::join!(connecting, accept);
        (viewer.unwrap(), host)
    }

    #[tokio::test]
    async fn both_sides_agree_on_what_the_older_one_knows() {
        let folder = Folder::new("versions");
        let host = host_config(folder.keys(Side::Host), &TRANSPORT).unwrap();
        let any = (std::net::Ipv4Addr::LOCALHOST, 0).into();
        let host = Endpoint::server(host, any).unwrap();
        let viewer = Endpoint::client(any).unwrap();
        let keys = folder.keys(Side::Viewer);
        for version in [
            proto::WITH_LANES - 1,
            proto::WITH_VIDEO - 1,
            proto::WITH_FULL - 1,
            proto::VERSION,
        ] {
            let config = older_viewer_config(version, &keys, None, &TRANSPORT).unwrap();
            let to = host.local_addr().unwrap();
            let connecting = viewer.connect_with(config, to, HOST_NAME).unwrap();
            let accept = async { host.accept().await.unwrap().await.unwrap() };
            let (near, far) = tokio::join!(connecting, accept);
            for side in [near.unwrap(), far] {
                assert_eq!(crate::version(&side), version);
            }
        }
    }

    #[tokio::test]
    async fn a_proof_is_good_for_one_code_between_two_keys_in_one_connection() {
        let folder = Folder::new("proof");
        let viewer_keys = folder.keys(Side::Viewer);
        let (host, viewer) = (folder.keys(Side::Host).identity(), viewer_keys.identity());
        let (near, far) = connect(folder.keys(Side::Host), &viewer_keys).await;
        let code = crate::Code::random().unwrap();
        let proof = code.proof(&near, host, viewer).unwrap();
        assert!(code.is_proven(&proof, &far, host, viewer).unwrap());

        let other = crate::Code::random().unwrap();
        assert!(!other.is_proven(&proof, &far, host, viewer).unwrap());
        assert!(!code.is_proven(&proof, &far, viewer, viewer).unwrap());
        assert!(!code.is_proven(&proof, &far, host, host).unwrap());
        let (_near, later) = connect(folder.keys(Side::Host), &viewer_keys).await;
        assert!(!code.is_proven(&proof, &later, host, viewer).unwrap());
    }

    #[tokio::test]
    async fn only_the_expected_host_and_post_quantum_keys_connect() {
        let folder = Folder::new("ours");
        let host = || folder.keys(Side::Host);
        let keys = folder.keys(Side::Viewer);
        let expected = Some(host().identity());
        let hybrid = || provider(POST_QUANTUM);

        for expected in [expected, None] {
            let viewer = viewer_tls(&keys, expected, hybrid()).unwrap();
            assert_eq!(outcome(host(), viewer).await.unwrap(), keys.identity());
        }

        let classical = provider(kx_group::X25519);
        let viewer = viewer_tls(&keys, expected, classical).unwrap();
        let error = outcome(host(), viewer).await.unwrap_err().to_string();
        assert!(error.contains("handshake"), "{error}");

        let stranger = Folder::new("stranger");
        let viewer = viewer_tls(&keys, expected, hybrid()).unwrap();
        let error = outcome(stranger.keys(Side::Host), viewer).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("cert"), "{error}");

        // Somebody who shows the host's certificate without having its key.
        let thief = Keys {
            own: host().own,
            private: stranger.keys(Side::Host).private,
        };
        let viewer = viewer_tls(&keys, expected, hybrid()).unwrap();
        assert!(outcome(thief, viewer).await.is_err());

        // A key that a quantum computer could break.
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let certificate = rcgen::CertificateParams::new([HOST_NAME.to_owned()]).unwrap();
        let classical = Keys {
            own: certificate.self_signed(&pair).unwrap().der().clone(),
            private: rustls::pki_types::PrivatePkcs8KeyDer::from(pair.serialize_der()).into(),
        };
        let viewer = viewer_tls(&classical, None, hybrid());
        let refused = match viewer {
            Ok(viewer) => outcome(host(), viewer).await.is_err(),
            Err(_) => true,
        };
        assert!(refused);
    }
}
