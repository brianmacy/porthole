//! The parts of the S1 spike that later spikes reuse. See `main.rs` for the program.

#![forbid(unsafe_code)]

pub mod host;
pub mod viewer;
pub mod wire;

use std::{error::Error, fmt::Display, fs, time::SystemTime};

use serde::de::DeserializeOwned;
use tracing_subscriber::EnvFilter;

pub type Failure = Box<dyn Error + Send + Sync>;

/// Warnings go to stderr unless `RUST_LOG` says otherwise.
pub fn start_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
}

pub fn load<T: DeserializeOwned>(path: &str) -> Result<T, Failure> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(serde_saphyr::from_str(&text).map_err(|e| format!("{path}: {e}"))?)
}

pub fn log(message: impl Display) {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    println!("{now} {message}");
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
