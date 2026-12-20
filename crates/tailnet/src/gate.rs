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

    /// Asks whether to listen to `ip`, and remembers the answer. Anything unknown is refused. What was remembered does
    /// for the packets of a connection, but each new connection asks: the address may have changed hands since.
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
pub fn is_allowed(allowed: &[String], login_name: &str) -> bool {
    !login_name.is_empty() && allowed.iter().any(|a| a.eq_ignore_ascii_case(login_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_new_connection_does_not_count_on_what_is_remembered() {
        let here = std::sync::Arc::new(Mutex::new("alice@example.com"));
        let login_of: LoginOf = Box::new({
            let here = here.clone();
            move |_| {
                let login = here.lock().unwrap().to_owned();
                Box::pin(async move { Ok(Some(login)) })
            }
        });
        let gate = Gate::new(login_of, vec!["alice@example.com".to_owned()]);
        let ip = [100, 64, 0, 1].into();
        assert!(gate.look_up(ip).await);
        *here.lock().unwrap() = "mallory@example.com";
        assert_eq!(gate.known(ip), Known::Yes(true));
        assert!(!gate.look_up(ip).await);
        assert_eq!(gate.known(ip), Known::Yes(false));
    }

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
