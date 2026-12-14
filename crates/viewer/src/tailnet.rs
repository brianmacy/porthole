//! Finds the Macs on the tailnet that run Porthole, by asking the Tailscale app on this Mac.

use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::{process::Command, task::JoinSet, time::timeout};
use tracing::debug;

/// Tailscale answers from memory.
const PATIENCE: Duration = Duration::from_secs(5);
/// Questions to Tailscale at the same time.
const AT_ONCE: usize = 8;

/// A Mac that can be connected to.
#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    /// Tailscale's, and different after the Mac has joined anew.
    pub id: String,
    pub name: String,
    pub address: SocketAddr,
    pub online: bool,
    /// The login name of whoever it belongs to, if that is somebody else.
    pub owner: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Tailnet {
    /// The login name of whoever uses this Mac.
    pub login: Option<String>,
    pub hosts: Vec<Host>,
    /// Other Macs of this user, which do not run Porthole.
    pub others: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    this: Option<Peer>,
    // Null on an empty tailnet.
    peer: Option<BTreeMap<String, Peer>>,
    user: Option<BTreeMap<String, User>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    login_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Peer {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(default)]
    host_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(rename = "UserID")]
    user: u64,
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<IpAddr>>,
    #[serde(default)]
    online: bool,
}

impl Peer {
    fn name(&self) -> String {
        let name = self.dns_name.split('.').next().filter(|n| !n.is_empty());
        name.unwrap_or(&self.host_name).to_owned()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Whois {
    node: Node,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    hostinfo: Option<Announcement>,
}

/// What a device tells everyone on its tailnet about itself.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Announcement {
    #[serde(default)]
    app: String,
}

/// The port from something like `tailscale-rs (porthole/0.1.0 port/4500)`.
fn port(app: &str) -> Option<u16> {
    let mut words = app.split([' ', '(', ')']);
    words.find(|word| word.starts_with("porthole/"))?;
    words.next()?.strip_prefix("port/")?.parse().ok()
}

/// `None` if Tailscale is missing or not connected.
pub async fn find(programs: &[PathBuf]) -> Result<Option<Tailnet>> {
    let Some(program) = programs.iter().find(|program| program.exists()) else {
        return Ok(None);
    };
    let status: Status = ask(program, &["status", "--json"]).await?;
    if status.backend_state != "Running" {
        debug!(status.backend_state, "Tailscale is not connected");
        return Ok(None);
    }
    let user = status.this.map(|this| this.user);
    let mut waiting = status.peer.unwrap_or_default().into_values();
    let mut asking = JoinSet::new();
    let users = status.user.unwrap_or_default();
    let name = |id: u64| {
        users
            .get(&id.to_string())
            .map(|user| user.login_name.clone())
    };
    let mut tailnet = Tailnet {
        login: user.and_then(name),
        ..Tailnet::default()
    };
    loop {
        while asking.len() < AT_ONCE
            && let Some(peer) = waiting.next()
        {
            // Our own node does not say which system it runs on.
            let address = peer.addresses.iter().flatten().find(|ip| ip.is_ipv4());
            if let (Some(&address), "" | "macOS") = (address, peer.os.as_str()) {
                let program = program.clone();
                asking.spawn(async move {
                    let question = ["whois", "--json", &address.to_string()];
                    (address, peer, ask::<Whois>(&program, &question).await)
                });
            }
        }
        let Some(answer) = asking.join_next().await else {
            break;
        };
        let (address, peer, whois) = answer?;
        // A device can vanish between both questions.
        let whois = whois
            .inspect_err(|e| debug!("skipped a device: {e:#}"))
            .ok();
        let announced = whois.and_then(|whois| whois.node.hostinfo);
        match announced.and_then(|announced| port(&announced.app)) {
            Some(port) => tailnet.hosts.push(Host {
                name: peer.name(),
                address: (address, port).into(),
                online: peer.online,
                // A device can say anything about itself, but not whom it belongs to.
                owner: (Some(peer.user) != user)
                    .then(|| name(peer.user).unwrap_or_else(|| "somebody unknown".to_owned())),
                id: peer.id,
            }),
            None if peer.os == "macOS" && Some(peer.user) == user => {
                tailnet.others.push(peer.name());
            }
            None => {}
        }
    }
    tailnet
        .hosts
        .sort_by(|a, b| b.online.cmp(&a.online).then(a.name.cmp(&b.name)));
    tailnet.others.sort();
    Ok(Some(tailnet))
}

async fn ask<T: DeserializeOwned>(program: &PathBuf, question: &[&str]) -> Result<T> {
    let mut command = Command::new(program);
    command
        .args(question)
        // The app and the command are the same program, which otherwise guesses.
        .env("TAILSCALE_BE_CLI", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(PATIENCE, command.output())
        .await
        .context("Tailscale does not answer")?
        .with_context(|| program.display().to_string())?;
    ensure!(
        output.status.success(),
        "Tailscale: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("Tailscale's answer makes no sense")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_announcement_counts() {
        assert_eq!(port("tailscale-rs (porthole/0.1.0 port/4500)"), Some(4500));
        for other in [
            "",
            "tailscale-rs (remote-desktop)",
            "tailscale-rs (porthole/0.1.0)",
            "porthole/0.1.0 port/99999",
            "port/4500",
        ] {
            assert_eq!(port(other), None, "{other}");
        }
    }

    /// Needs a connected Tailscale app: `cargo test -p viewer -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "depends on this Mac's tailnet"]
    async fn lists_the_tailnet() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/viewer.yaml");
        let config: crate::Config = mux::load(path.as_ref()).unwrap();
        let tailnet = find(&config.tailscale).await.unwrap().unwrap();
        println!(
            "{} hosts, {} other Macs",
            tailnet.hosts.len(),
            tailnet.others.len()
        );
    }
}
