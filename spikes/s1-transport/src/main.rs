//! S1 spike (throwaway): our own Tailscale node as the host, measured from an ordinary Mac.
//!
//! Usage: `s1-transport host <host.yaml>` or
//! `s1-transport viewer <viewer.yaml> who|rtt|loss|tcp|watch`.

#![forbid(unsafe_code)]

use std::env;

use s1_transport::{Failure, host, load, start_logging, viewer};

fn main() -> Result<(), Failure> {
    start_logging();
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["host", path] => tokio::runtime::Runtime::new()?.block_on(host::run(load(path)?)),
        ["viewer", path, test] => viewer::run(&load(path)?, test),
        _ => Err("usage: s1-transport host <yaml> | viewer <yaml> who|rtt|loss|tcp|watch".into()),
    }
}
