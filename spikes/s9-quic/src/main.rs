//! S9 spike (throwaway): a post-quantum QUIC session through our own Tailscale node.
//!
//! Usage: `s9-quic keygen <ecdsa-p256|ml-dsa-44|ml-dsa-65|ml-dsa-87> <new folder>`,
//! `s9-quic host <S1 host.yaml> <host.yaml>` or
//! `s9-quic viewer <viewer.yaml> connect|refused|rtt|loss|stream`.

#![forbid(unsafe_code)]

mod host;
mod session;
mod socket;
mod viewer;

use std::{env, path::Path};

use s1_transport::{Failure, load, start_logging};

#[tokio::main]
async fn main() -> Result<(), Failure> {
    start_logging();
    // For tailscale-rs, which cannot choose when two are built in.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| "a cryptography provider is already installed")?;
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["keygen", algorithm, folder] => session::generate_keys(algorithm, Path::new(folder)),
        ["host", node, quic] => host::run(load(node)?, load(quic)?).await,
        ["viewer", path, test] => viewer::run(&load(path)?, test).await,
        _ => Err(
            "usage: s9-quic keygen <algorithm> <folder> | host <S1 yaml> <yaml> | \
                  viewer <yaml> connect|refused|rtt|loss|stream"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_configs_load() {
        let path = |name| format!("{}/config/{name}", env!("CARGO_MANIFEST_DIR"));
        load::<host::Config>(&path("host.yaml")).unwrap();
        load::<viewer::Config>(&path("viewer.yaml")).unwrap();
    }
}
