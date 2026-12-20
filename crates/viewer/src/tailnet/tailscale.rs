//! Tailscale's own app, asked through its command: `status --json`, then `whois --json` for each device that
//! may be a Mac running Porthole.

use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::{process::Command, task::JoinSet, time::timeout};
use tracing::debug;

use super::{Asking, AskingWay, Device, Source, Tailnet, Way, tailnet};

/// Tailscale answers from memory.
const PATIENCE: Duration = Duration::from_secs(5);
/// Questions to Tailscale at the same time.
const AT_ONCE: usize = 8;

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

impl Status {
    fn way(&self, address: IpAddr) -> Option<Way> {
        let mut peers = self.peer.iter().flat_map(BTreeMap::values);
        let is_it = |peer: &&Peer| peer.addresses.iter().flatten().any(|&ip| ip == address);
        peers.find(is_it)?.way()
    }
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
    /// Whether there was traffic lately.
    #[serde(default)]
    active: bool,
    /// Where it is reached directly, or nothing.
    #[serde(default)]
    cur_addr: String,
    #[serde(default)]
    peer_relay: String,
}

impl Peer {
    /// `None` without traffic. `Relay` says nothing: it is always there, also if it is not used.
    fn way(&self) -> Option<Way> {
        if !self.active {
            None
        } else if !self.cur_addr.is_empty() {
            Some(Way::Direct)
        } else if !self.peer_relay.is_empty() {
            Some(Way::PeerRelay)
        } else {
            Some(Way::Relay)
        }
    }

    fn name(&self) -> String {
        let name = self.dns_name.split('.').next().filter(|n| !n.is_empty());
        name.unwrap_or(&self.host_name).to_owned()
    }

    /// As every app describes it, without what it announces.
    fn device(self) -> Device {
        Device {
            name: self.name(),
            ipv4: self.addresses.iter().flatten().find_map(|ip| match ip {
                IpAddr::V4(v4) => Some(*v4),
                IpAddr::V6(_) => None,
            }),
            id: self.id,
            os: self.os,
            user: Some(self.user),
            online: self.online,
            app: None,
        }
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

/// Tailscale's own app, through the first of these programs that exists.
pub struct Tailscale {
    programs: Vec<PathBuf>,
}

impl Tailscale {
    pub fn new(programs: &[PathBuf]) -> Tailscale {
        Tailscale {
            programs: programs.to_vec(),
        }
    }

    fn installed(&self) -> Option<&PathBuf> {
        self.programs.iter().find(|program| program.exists())
    }
}

impl Source for Tailscale {
    fn name(&self) -> &'static str {
        "Tailscale"
    }

    fn find(&self) -> Asking<'_> {
        Box::pin(async {
            let Some(program) = self.installed() else {
                return Ok(None);
            };
            find(program).await
        })
    }

    fn way(&self, address: IpAddr) -> AskingWay<'_> {
        Box::pin(async move {
            let Some(program) = self.installed() else {
                return Ok(None);
            };
            let status: Status = ask(program, &["status", "--json"]).await?;
            Ok((status.backend_state == "Running").then(|| status.way(address)))
        })
    }
}

/// `None` if Tailscale is not connected.
async fn find(program: &Path) -> Result<Option<Tailnet>> {
    let status: Status = ask(program, &["status", "--json"]).await?;
    if status.backend_state != "Running" {
        debug!(status.backend_state, "Tailscale is not connected");
        return Ok(None);
    }
    let user = status.this.map(|this| this.user);
    let mut waiting = status
        .peer
        .unwrap_or_default()
        .into_values()
        .map(Peer::device)
        .filter(Device::may_be_a_host);
    let mut asking = JoinSet::new();
    let mut devices = Vec::new();
    loop {
        while asking.len() < AT_ONCE
            && let Some(device) = waiting.next()
        {
            let program = program.to_path_buf();
            asking.spawn(async move {
                let address = device.ipv4.map(|ip| ip.to_string()).unwrap_or_default();
                let whois = ask::<Whois>(&program, &["whois", "--json", &address]).await;
                (device, whois)
            });
        }
        let Some(answer) = asking.join_next().await else {
            break;
        };
        let (mut device, whois) = answer?;
        // A device can vanish between both questions.
        let whois = whois
            .inspect_err(|e| debug!("skipped a device: {e:#}"))
            .ok();
        device.app = whois.and_then(|whois| whois.node.hostinfo).map(|it| it.app);
        devices.push(device);
    }
    let users = status.user.unwrap_or_default();
    let login = |id: u64| {
        users
            .get(&id.to_string())
            .map(|user| user.login_name.clone())
    };
    Ok(Some(tailnet(user, login, devices)))
}

async fn ask<T: DeserializeOwned>(program: &Path, question: &[&str]) -> Result<T> {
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
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// Tailscale's command for the tests' made-up tailnet (see `tailnet::tests::expected`): a script that
    /// prints its answers in the shape of Tailscale's own, from `tests/data/tailscale`. `connected` false makes
    /// it a Tailscale that is installed but stopped.
    pub(crate) fn command(dir: &Path, connected: bool) -> PathBuf {
        let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/tailscale");
        let status = if connected {
            format!("cat '{data}/status.json'")
        } else {
            r#"echo '{"BackendState": "Stopped"}'"#.to_owned()
        };
        let script = format!(
            "#!/bin/sh\n\
             case \"$1 $2\" in\n\
             'status --json') {status} ;;\n\
             'whois --json') f='{data}/whois-'\"$3\".json; [ -f \"$f\" ] && cat \"$f\" || {{ echo 'no such device' >&2; exit 1; }} ;;\n\
             *) exit 2 ;;\n\
             esac\n"
        );
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(if connected { "tailscale" } else { "stopped" });
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A folder of its own for each test.
    pub(crate) fn folder(test: &str) -> PathBuf {
        std::env::temp_dir().join(format!("porthole-{test}-{}", std::process::id()))
    }

    /// What Tailscale 1.106.4 answers, with other names and addresses, and only the fields about the way.
    #[test]
    fn it_knows_the_way() {
        let status = |fields: &str| -> Status {
            let answer = format!(
                r#"{{"BackendState": "Running", "Self": null, "User": null, "Peer": {{
                    "nodekey:01": {{"ID": "n1", "HostName": "other", "OS": "linux", "UserID": 1, "Online": true,
                        "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"],
                        "CurAddr": "192.0.2.1:41641", "Relay": "nyc", "PeerRelay": "", "Active": true}},
                    "nodekey:02": {{"ID": "n2", "HostName": "mini", "OS": "", "UserID": 1, "Online": true,
                        "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"], {fields}}}
                }}}}"#
            );
            serde_json::from_str(&answer).unwrap()
        };
        let way = |fields| status(fields).way("100.64.0.2".parse().unwrap());

        let direct =
            r#""CurAddr": "192.0.2.2:41642", "Relay": "nyc", "PeerRelay": "", "Active": true"#;
        assert_eq!(way(direct), Some(Way::Direct));
        let relay = r#""CurAddr": "", "Relay": "nyc", "PeerRelay": "", "Active": true"#;
        assert_eq!(way(relay), Some(Way::Relay));
        let peer_relay =
            r#""CurAddr": "", "Relay": "nyc", "PeerRelay": "192.0.2.3:7777:vni:1", "Active": true"#;
        assert_eq!(way(peer_relay), Some(Way::PeerRelay));
        let idle = r#""CurAddr": "", "Relay": "nyc", "PeerRelay": "", "Active": false"#;
        assert_eq!(way(idle), None);

        let unknown = status(direct).way("100.64.0.3".parse().unwrap());
        assert_eq!(unknown, None);
    }

    #[tokio::test]
    async fn lists_what_tailscale_says() {
        let dir = folder("tailscale");
        let tailscale = Tailscale::new(&[dir.join("missing"), command(&dir, true)]);
        assert_eq!(
            tailscale.find().await.unwrap(),
            Some(super::super::tests::expected())
        );
        let stopped = Tailscale::new(&[command(&dir, false)]);
        assert_eq!(stopped.find().await.unwrap(), None);
        assert_eq!(
            Tailscale::new(&[dir.join("missing")]).find().await.unwrap(),
            None
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
