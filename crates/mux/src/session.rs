//! QUIC settings for both sides: a hybrid post-quantum key exchange and pinned keys, nothing else.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use quinn::{
    TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    ClientConfig, ServerConfig,
    client::Resumption,
    crypto::{
        CryptoProvider, SupportedKxGroup,
        aws_lc_rs::{self, cipher_suite, kx_group},
    },
    server::{NoServerSessionStorage, WebPkiClientVerifier},
    version::TLS13,
};
use serde::Deserialize;

use crate::Keys;

/// The name in the host's certificate. Only the pinned key matters.
pub const HOST_NAME: &str = "remote-desktop-host";
/// The viewer closes the connection with this code when its user has left for good.
pub const LEFT: u8 = 2;
const PROTOCOL: &[u8] = b"rdd/1";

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
            .max_idle_timeout(Some(quinn::VarInt::from_u32(self.idle_timeout_ms).into()))
            .keep_alive_interval(Some(Duration::from_secs(1)))
            // The viewer opens the only stream there is.
            .max_concurrent_bidi_streams(1_u8.into())
            .max_concurrent_uni_streams(0_u8.into())
            .datagram_receive_buffer_size(None);
        Arc::new(config)
    }
}

/// The only key exchange both sides use, half classical and half post-quantum.
const POST_QUANTUM: &dyn SupportedKxGroup = kx_group::X25519MLKEM768;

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

fn host_tls(keys: Keys) -> Result<ServerConfig> {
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

/// For the host's endpoint.
pub fn host_config(keys: Keys, transport: &Transport) -> Result<quinn::ServerConfig> {
    let tls = QuicServerConfig::try_from(host_tls(keys)?)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls));
    config.transport_config(transport.config());
    Ok(config)
}

fn viewer_tls(keys: Keys, provider: Arc<CryptoProvider>) -> Result<ClientConfig> {
    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_root_certificates(keys.trusted_peer()?)
        .with_client_auth_cert(vec![keys.own], keys.private)?;
    tls.alpn_protocols = vec![PROTOCOL.to_vec()];
    tls.resumption = Resumption::disabled();
    Ok(tls)
}

/// For the viewer's endpoint.
pub fn viewer_config(keys: Keys, transport: &Transport) -> Result<quinn::ClientConfig> {
    configure(viewer_tls(keys, provider(POST_QUANTUM))?, transport)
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
    use crate::{Side, generate};

    const TRANSPORT: Transport = Transport {
        mtu: 1252,
        idle_timeout_ms: 5000,
    };

    /// Keys of both sides.
    struct Folder(PathBuf);

    impl Folder {
        fn new(test: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("mux-{}-{test}", std::process::id()));
            generate(&folder, Side::Host).unwrap();
            generate(&folder, Side::Viewer).unwrap();
            Self(folder)
        }

        fn keys(&self, side: Side) -> Keys {
            Keys::load(&self.0, side).unwrap()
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
        let mode = |name| {
            let file = fs::metadata(folder.0.join(name)).unwrap();
            file.permissions().mode() & 0o777
        };
        assert_eq!(mode("host.key"), 0o600);
        assert_eq!(mode("viewer.key"), 0o600);
        assert!(generate(&folder.0, Side::Host).is_err());
    }

    /// Runs the handshake and checks what both sides agreed on.
    #[test]
    fn sessions_use_the_hybrid_exchange_and_a_256_bit_cipher() {
        let folder = Folder::new("cipher");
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
            let group = side.negotiated_key_exchange_group().unwrap().name();
            assert_eq!(group, NamedGroup::X25519MLKEM768);
        }
    }

    /// Connects over this Mac's own network and returns why the host or the viewer refused.
    async fn outcome(host: Keys, viewer: ClientConfig) -> Result<()> {
        let host = host_config(host, &TRANSPORT)?;
        let host = Endpoint::server(host, ([127, 0, 0, 1], 0).into())?;
        let address = host.local_addr()?;
        let accepted = tokio::spawn(async move {
            let incoming = host.accept().await.expect("the endpoint is open");
            anyhow::Ok(incoming.await?.accept_bi().await?)
        });
        let mut endpoint = Endpoint::client(([127, 0, 0, 1], 0).into())?;
        endpoint.set_default_client_config(configure(viewer, &TRANSPORT)?);
        let connection = endpoint.connect(address, HOST_NAME)?.await?;
        let (mut send, _receive) = connection.open_bi().await?;
        crate::write(&mut send, &proto::FromViewer::Shown { sequence: 0 }).await?;
        accepted.await?.map(drop)
    }

    #[tokio::test]
    async fn only_the_pinned_keys_and_the_hybrid_exchange_connect() {
        let ours = Folder::new("ours");
        let other = Folder::new("other");
        let host = || ours.keys(Side::Host);
        let hybrid = || provider(POST_QUANTUM);

        let viewer = viewer_tls(ours.keys(Side::Viewer), hybrid()).unwrap();
        outcome(host(), viewer).await.unwrap();

        let classical = provider(kx_group::X25519);
        let viewer = viewer_tls(ours.keys(Side::Viewer), classical).unwrap();
        let error = outcome(host(), viewer).await.unwrap_err().to_string();
        assert!(error.contains("handshake"), "{error}");

        // A viewer that the host does not know.
        fs::copy(ours.0.join("host.pem"), other.0.join("host.pem")).unwrap();
        let viewer = viewer_tls(other.keys(Side::Viewer), hybrid()).unwrap();
        let error = outcome(host(), viewer).await.unwrap_err().to_string();
        assert!(error.contains("cert"), "{error}");

        // A host that the viewer does not know.
        let stranger = Folder::new("stranger");
        let viewer = viewer_tls(ours.keys(Side::Viewer), hybrid()).unwrap();
        let error = outcome(stranger.keys(Side::Host), viewer).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("cert"), "{error}");
    }
}
