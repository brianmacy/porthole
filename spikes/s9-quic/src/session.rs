//! QUIC settings for both sides: a hybrid post-quantum key exchange and pinned keys, nothing else.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};

use quinn::{
    TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rcgen::{CertificateParams, KeyPair, SignatureAlgorithm};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    client::Resumption,
    crypto::{
        CryptoProvider, SupportedKxGroup,
        aws_lc_rs::{self, cipher_suite, kx_group},
    },
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject},
    server::{NoServerSessionStorage, WebPkiClientVerifier},
    version::TLS13,
};
use s1_transport::Failure;
use serde::Deserialize;

/// The name in the host's certificate. Only the pinned key matters.
pub const HOST_NAME: &str = "remote-desktop-host";
const VIEWER_NAME: &str = "remote-desktop-viewer";
const PROTOCOL: &[u8] = b"rd-s9";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transport {
    /// QUIC packets this big fit Tailscale's 1280-byte MTU over IPv4.
    mtu: u16,
    idle_timeout_ms: u32,
    datagram_buffer_bytes: usize,
}

impl Transport {
    fn config(&self) -> Arc<TransportConfig> {
        let mut config = TransportConfig::default();
        config
            .initial_mtu(self.mtu)
            // Or heavy loss makes quinn use smaller packets, which our datagrams do not fit.
            .min_mtu(self.mtu)
            .mtu_discovery_config(None)
            .max_idle_timeout(Some(quinn::VarInt::from_u32(self.idle_timeout_ms).into()))
            .keep_alive_interval(Some(Duration::from_secs(1)))
            .datagram_receive_buffer_size(Some(self.datagram_buffer_bytes));
        Arc::new(config)
    }
}

/// One side's own key, and the certificate of the only peer it accepts.
pub struct Keys {
    own: CertificateDer<'static>,
    private: PrivateKeyDer<'static>,
    peer: CertificateDer<'static>,
}

#[derive(Clone, Copy)]
pub enum Side {
    Host,
    Viewer,
}

impl Side {
    fn name(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Viewer => "viewer",
        }
    }
}

impl Keys {
    pub fn load(folder: &Path, side: Side) -> Result<Self, Failure> {
        let peer = match side {
            Side::Host => Side::Viewer,
            Side::Viewer => Side::Host,
        };
        let certificate = |side: Side| {
            let path = folder.join(format!("{}.pem", side.name()));
            CertificateDer::from_pem_file(&path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let path = folder.join(format!("{}.key", side.name()));
        Ok(Self {
            own: certificate(side)?,
            private: PrivateKeyDer::from_pem_file(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?,
            peer: certificate(peer)?,
        })
    }

    /// The same peer, but with a key of our own that it has never seen.
    pub fn with_unknown_key(self) -> Result<Self, Failure> {
        let (own, private) = new_key("ecdsa-p256", VIEWER_NAME)?;
        Ok(Self {
            own: own.der().clone(),
            private: PrivatePkcs8KeyDer::from(private.serialize_der()).into(),
            peer: self.peer,
        })
    }

    fn trusted_peer(&self) -> Result<Arc<RootCertStore>, Failure> {
        let mut roots = RootCertStore::empty();
        roots.add(self.peer.clone())?;
        Ok(Arc::new(roots))
    }
}

pub fn generate_keys(algorithm: &str, folder: &Path) -> Result<(), Failure> {
    fs::DirBuilder::new().mode(0o700).create(folder)?;
    for (side, name) in [(Side::Host, HOST_NAME), (Side::Viewer, VIEWER_NAME)] {
        let (certificate, key) = new_key(algorithm, name)?;
        fs::write(
            folder.join(format!("{}.pem", side.name())),
            certificate.pem(),
        )?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(folder.join(format!("{}.key", side.name())))?
            .write_all(key.serialize_pem().as_bytes())?;
    }
    Ok(())
}

fn new_key(algorithm: &str, name: &str) -> Result<(rcgen::Certificate, KeyPair), Failure> {
    let algorithm: &'static SignatureAlgorithm = match algorithm {
        "ecdsa-p256" => &rcgen::PKCS_ECDSA_P256_SHA256,
        "ml-dsa-44" => &rcgen::PKCS_ML_DSA_44,
        "ml-dsa-65" => &rcgen::PKCS_ML_DSA_65,
        "ml-dsa-87" => &rcgen::PKCS_ML_DSA_87,
        _ => return Err(format!("unknown algorithm {algorithm}").into()),
    };
    let key = KeyPair::generate_for(algorithm)?;
    let certificate = CertificateParams::new([name.to_owned()])?.self_signed(&key)?;
    Ok((certificate, key))
}

/// The only key exchange both sides use, half classical and half post-quantum.
pub const POST_QUANTUM: &dyn SupportedKxGroup = kx_group::X25519MLKEM768;
/// Only to check that the host refuses it.
pub const CLASSICAL: &dyn SupportedKxGroup = kx_group::X25519;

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

fn host_tls(keys: Keys) -> Result<ServerConfig, Failure> {
    let provider = provider(POST_QUANTUM);
    let viewers =
        WebPkiClientVerifier::builder_with_provider(keys.trusted_peer()?, provider.clone())
            .build()?;
    let mut tls = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(viewers)
        .with_single_cert(vec![keys.own], keys.private)?;
    tls.alpn_protocols = vec![PROTOCOL.to_vec()];
    // Every connection proves both keys again.
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    tls.ignore_client_order = true;
    Ok(tls)
}

pub fn host_config(keys: Keys, transport: &Transport) -> Result<quinn::ServerConfig, Failure> {
    let tls = QuicServerConfig::try_from(host_tls(keys)?)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls));
    config.transport_config(transport.config());
    Ok(config)
}

fn viewer_tls(keys: Keys, provider: Arc<CryptoProvider>) -> Result<ClientConfig, Failure> {
    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_root_certificates(keys.trusted_peer()?)
        .with_client_auth_cert(vec![keys.own], keys.private)?;
    tls.alpn_protocols = vec![PROTOCOL.to_vec()];
    tls.resumption = Resumption::disabled();
    Ok(tls)
}

pub fn viewer_config(
    keys: Keys,
    transport: &Transport,
    key_exchange: &'static dyn SupportedKxGroup,
) -> Result<quinn::ClientConfig, Failure> {
    let tls = QuicClientConfig::try_from(viewer_tls(keys, provider(key_exchange))?)?;
    let mut config = quinn::ClientConfig::new(Arc::new(tls));
    config.transport_config(transport.config());
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, path::PathBuf};

    use quinn::{Connection, Endpoint, crypto::rustls::HandshakeData};

    use super::*;
    use crate::{host, viewer};

    const TRANSPORT: Transport = Transport {
        mtu: 1252,
        idle_timeout_ms: 5000,
        datagram_buffer_bytes: 1 << 20,
    };

    struct Folder(PathBuf);

    impl Folder {
        fn with_keys(algorithm: &str, test: &str) -> Self {
            let name = format!("s9-{}-{test}-{algorithm}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            generate_keys(algorithm, &folder).unwrap();
            Self(folder)
        }

        fn keys(&self, side: Side) -> Keys {
            Keys::load(&self.0, side).unwrap()
        }

        fn start_host(&self) -> SocketAddr {
            let config = host_config(self.keys(Side::Host), &TRANSPORT).unwrap();
            let endpoint = Endpoint::server(config, ([127, 0, 0, 1], 0).into()).unwrap();
            let address = endpoint.local_addr().unwrap();
            tokio::spawn(async move {
                while let Some(incoming) = endpoint.accept().await {
                    if let Ok(connection) = incoming.await {
                        tokio::spawn(host::serve(connection));
                    }
                }
            });
            address
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    async fn connect(
        host: SocketAddr,
        keys: Keys,
        key_exchange: &'static dyn SupportedKxGroup,
    ) -> Result<Connection, Failure> {
        let mut endpoint = Endpoint::client(([127, 0, 0, 1], 0).into())?;
        endpoint.set_default_client_config(viewer_config(keys, &TRANSPORT, key_exchange)?);
        let connection = viewer::open(&endpoint, host).await?;
        viewer::transfer(&connection, 100_000, 50_000).await?;
        Ok(connection)
    }

    #[tokio::test]
    async fn every_kind_of_key_connects_with_the_hybrid_exchange() {
        for algorithm in ["ecdsa-p256", "ml-dsa-44", "ml-dsa-65", "ml-dsa-87"] {
            let folder = Folder::with_keys(algorithm, "connects");
            let host = folder.start_host();
            let connection = connect(host, folder.keys(Side::Viewer), POST_QUANTUM)
                .await
                .unwrap();
            let details = connection.handshake_data().unwrap();
            let details = details.downcast::<HandshakeData>().unwrap();
            assert_eq!(details.negotiated_key_exchange_group, POST_QUANTUM.name());
        }
    }

    #[test]
    fn sessions_use_a_256_bit_cipher() {
        use rustls::{
            CipherSuite,
            quic::{ClientConnection, Connection, KeyChange, ServerConnection, Space, Version},
        };

        let folder = Folder::with_keys("ecdsa-p256", "cipher");
        let host = Arc::new(host_tls(folder.keys(Side::Host)).unwrap());
        // Even a viewer that would rather use the 128-bit one gets the host's choice.
        let mut provider = CryptoProvider::clone(&provider(POST_QUANTUM));
        provider.cipher_suites.reverse();
        let viewer = viewer_tls(folder.keys(Side::Viewer), provider.into()).unwrap();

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
        }
    }

    #[tokio::test]
    async fn classical_exchange_and_wrong_keys_are_refused() {
        let folder = Folder::with_keys("ecdsa-p256", "refuses");
        let other = Folder::with_keys("ecdsa-p256", "refuses-other");
        let host = folder.start_host();
        let refusal = async |keys, exchange| {
            let error = connect(host, keys, exchange).await.err();
            error.expect("the connection was accepted").to_string()
        };

        let error = refusal(folder.keys(Side::Viewer), CLASSICAL).await;
        assert!(error.contains("handshake"), "{error}");
        let unknown = folder.keys(Side::Viewer).with_unknown_key().unwrap();
        let error = refusal(unknown, POST_QUANTUM).await;
        assert!(error.contains("cert"), "{error}");
        // The viewer refuses a host whose key it does not know.
        let error = refusal(other.keys(Side::Viewer), POST_QUANTUM).await;
        assert!(error.contains("cert"), "{error}");
    }
}
