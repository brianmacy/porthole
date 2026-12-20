//! Decides who is heard.

use std::{
    collections::HashMap,
    net::IpAddr,
    pin::Pin,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::time::timeout;
use tracing::{info, warn};

/// Look the user up again after this long, because an address can change hands.
const RECHECK: Duration = Duration::from_secs(5);
/// Until then, what is known counts while the next lookup runs.
const OUTDATED: Duration = Duration::from_secs(30);
/// A lookup that takes longer has failed.
const PATIENCE: Duration = Duration::from_secs(10);
/// Forget everyone when more addresses than this are remembered.
const MAX_KNOWN: usize = 1024;

/// Finds the login name of whoever is at an address, or that no user is, such as at a tagged device.
pub type LoginOf = Box<
    dyn Fn(IpAddr) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send>> + Send + Sync,
>;

pub struct Gate {
    login_of: LoginOf,
    allowed: Vec<String>,
    known: Mutex<HashMap<IpAddr, (Instant, Verdict)>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Allowed(String),
    Refused(String),
}

/// What is known about an address without a lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// Whether it is heard.
    Yes(bool),
    /// The same, but it is time for another lookup.
    Outdated(bool),
    No,
}

impl Gate {
    pub fn new(login_of: LoginOf, allowed: Vec<String>) -> Self {
        Self {
            login_of,
            allowed,
            known: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<IpAddr, (Instant, Verdict)>> {
        // Every change is complete before anything can panic.
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Never waits.
    pub fn known(&self, ip: IpAddr) -> Known {
        let known = self.lock();
        let Some((checked, verdict)) = known.get(&ip) else {
            return Known::No;
        };
        let admitted = matches!(verdict, Verdict::Allowed(_));
        match checked.elapsed() {
            age if age < RECHECK => Known::Yes(admitted),
            age if age < OUTDATED => Known::Outdated(admitted),
            _ => Known::No,
        }
    }

    /// Whether to listen to `ip`. Anything unknown is refused.
    pub async fn admits(&self, ip: IpAddr) -> bool {
        match self.known(ip) {
            Known::Yes(admitted) => admitted,
            Known::Outdated(_) | Known::No => self.look_up(ip).await,
        }
    }

    /// Asks again, and remembers the answer.
    pub async fn look_up(&self, ip: IpAddr) -> bool {
        let verdict = self.verdict(ip).await;
        let admitted = matches!(verdict, Verdict::Allowed(_));
        let mut known = self.lock();
        if known.get(&ip).is_none_or(|(_, old)| *old != verdict) {
            match &verdict {
                Verdict::Allowed(user) => info!(%ip, user, "allowed"),
                Verdict::Refused(reason) => warn!(%ip, reason, "refused"),
            }
        }
        if known.len() >= MAX_KNOWN {
            known.clear();
        }
        known.insert(ip, (Instant::now(), verdict));
        admitted
    }

    async fn verdict(&self, ip: IpAddr) -> Verdict {
        match timeout(PATIENCE, (self.login_of)(ip)).await {
            Ok(Ok(Some(login))) if is_allowed(&self.allowed, &login) => Verdict::Allowed(login),
            Ok(Ok(Some(login))) => Verdict::Refused(format!("{login} is not on the list")),
            // Such as a tagged device.
            Ok(Ok(None)) => Verdict::Refused("no user".to_owned()),
            Ok(Err(e)) => Verdict::Refused(format!("lookup failed: {e}")),
            Err(_) => Verdict::Refused("the lookup took too long".to_owned()),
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
