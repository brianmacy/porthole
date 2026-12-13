//! S1 spike (throwaway): our own Tailscale node as the host, measured from an ordinary Mac.
//!
//! Usage: `s1-transport host <host.yaml>` or
//! `s1-transport viewer <viewer.yaml> who|rtt|loss|tcp|watch`.

#![forbid(unsafe_code)]

mod host;
mod viewer;
mod wire;

use std::{env, error::Error, fmt::Display, fs, time::SystemTime};

use serde::de::DeserializeOwned;
use tracing_subscriber::EnvFilter;

type Failure = Box<dyn Error + Send + Sync>;

fn main() -> Result<(), Failure> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["host", path] => tokio::runtime::Runtime::new()?.block_on(host::run(load(path)?)),
        ["viewer", path, test] => viewer::run(&load(path)?, test),
        _ => Err("usage: s1-transport host <yaml> | viewer <yaml> who|rtt|loss|tcp|watch".into()),
    }
}

fn load<T: DeserializeOwned>(path: &str) -> Result<T, Failure> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(serde_saphyr::from_str(&text).map_err(|e| format!("{path}: {e}"))?)
}

fn log(message: impl Display) {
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
