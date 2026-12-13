//! Decides who is heard.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use tailscale::Device;
use tracing::{info, warn};

/// Look the user up again after this long, because an address can change hands.
const RECHECK: Duration = Duration::from_secs(5);
/// Forget everyone when more addresses than this are remembered.
const MAX_KNOWN: usize = 1024;

pub struct Gate {
    device: Arc<Device>,
    allowed: Vec<String>,
    known: HashMap<IpAddr, (Instant, Verdict)>,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Allowed(String),
    Refused(String),
}

impl Gate {
    pub fn new(device: Arc<Device>, allowed: Vec<String>) -> Self {
        Self {
            device,
            allowed,
            known: HashMap::new(),
        }
    }

    /// Whether to listen to `ip`. Anything unknown is refused.
    pub async fn admits(&mut self, ip: IpAddr) -> bool {
        if let Some((checked, verdict)) = self.known.get(&ip)
            && checked.elapsed() < RECHECK
        {
            return matches!(verdict, Verdict::Allowed(_));
        }
        let verdict = self.look_up(ip).await;
        let admitted = matches!(verdict, Verdict::Allowed(_));
        if self.known.get(&ip).is_none_or(|(_, old)| *old != verdict) {
            match &verdict {
                Verdict::Allowed(user) => info!(%ip, user, "allowed"),
                Verdict::Refused(reason) => warn!(%ip, reason, "refused"),
            }
        }
        if self.known.len() >= MAX_KNOWN {
            self.known.clear();
        }
        self.known.insert(ip, (Instant::now(), verdict));
        admitted
    }

    async fn look_up(&self, ip: IpAddr) -> Verdict {
        match self.device.user_by_tailnet_ip(ip).await {
            Ok(Some(user)) if is_allowed(&self.allowed, &user.login_name) => {
                Verdict::Allowed(user.login_name)
            }
            Ok(Some(user)) => Verdict::Refused(format!("{} is not on the list", user.login_name)),
            // Such as a tagged device.
            Ok(None) => Verdict::Refused("no user".to_owned()),
            Err(e) => Verdict::Refused(format!("lookup failed: {e}")),
        }
    }
}

/// Login names are email addresses, so case does not matter.
fn is_allowed(allowed: &[String], login_name: &str) -> bool {
    !login_name.is_empty() && allowed.iter().any(|a| a.eq_ignore_ascii_case(login_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_users_are_allowed() {
        let allowed = ["Alice@example.com".to_owned()];
        assert!(is_allowed(&allowed, "alice@example.com"));
        assert!(!is_allowed(&allowed, "mallory@example.com"));
        assert!(!is_allowed(&allowed, "alice@example.com.evil.test"));
        assert!(!is_allowed(&[], "alice@example.com"));
        assert!(!is_allowed(&[String::new()], ""));
    }
}
