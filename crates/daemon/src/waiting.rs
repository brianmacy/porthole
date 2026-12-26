//! The connections that have not been let in yet. There are only so many, and whoever makes most of them loses them first, so
//! that nobody can keep the owner's own device out.

use std::{
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use mux::Refusals;
use tokio::sync::Notify;
use tracing::warn;

/// A viewer has one, and a few more when it tries again before the host has noticed that the last one is gone.
pub const PER_ADDRESS: usize = 4;
const IN_ALL: usize = 64;

struct Connection {
    from: IpAddr,
    /// Another connection has taken its place.
    replaced: Notify,
}

#[derive(Default)]
struct Waiting {
    /// The oldest first.
    connections: Vec<Arc<Connection>>,
    refusals: Refusals,
}

#[derive(Default)]
pub struct Places(Mutex<Waiting>);

/// Room for one connection, until it is let in or this is dropped.
pub struct Place {
    places: Arc<Places>,
    connection: Arc<Connection>,
}

impl Places {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        // Every change is complete before anything can panic.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// There is always room for a new one. If there are too many, the oldest from the same address has to go, or else the
    /// oldest from the address that has the most.
    pub fn take(self: &Arc<Self>, from: IpAddr) -> Place {
        let mut waiting = self.lock();
        let connections = &mut waiting.connections;
        let count = |from| connections.iter().filter(|it| it.from == from).count();
        let crowded = if count(from) >= PER_ADDRESS {
            Some(from)
        } else if connections.len() >= IN_ALL {
            connections
                .iter()
                .map(|it| it.from)
                .max_by_key(|it| count(*it))
        } else {
            None
        };
        if let Some(oldest) = connections.iter().position(|it| Some(it.from) == crowded) {
            let oldest = connections.remove(oldest);
            oldest.replaced.notify_one();
            if let Some(times) = waiting.refusals.count() {
                warn!(times, from = %oldest.from, "too many connections that are not let in yet; closed the oldest");
            }
        }
        let connection = Arc::new(Connection {
            from,
            replaced: Notify::new(),
        });
        waiting.connections.push(connection.clone());
        Place {
            places: self.clone(),
            connection,
        }
    }
}

impl Place {
    /// Gives the place back. Returns whether it was still there: whoever has lost it must not be let in. After this, nothing
    /// takes the connection's place any more.
    pub fn leave(&self) -> bool {
        let connections = &mut self.places.lock().connections;
        let before = connections.len();
        connections.retain(|it| !Arc::ptr_eq(it, &self.connection));
        connections.len() < before
    }

    /// Waits until another connection has taken the place.
    pub async fn lost(&self) {
        self.connection.replaced.notified().await;
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(number: usize) -> IpAddr {
        [100, 64, 0, u8::try_from(number).unwrap()].into()
    }

    #[test]
    fn one_address_takes_only_its_own_places() {
        let places = Arc::new(Places::default());
        let owner = places.take(address(1));
        let others: Vec<_> = (0..PER_ADDRESS + 1)
            .map(|_| places.take(address(2)))
            .collect();
        assert_eq!(places.lock().connections.len(), 1 + PER_ADDRESS);
        assert!(owner.leave());
        assert!(!others[0].leave());
        assert!(others[1..].iter().all(Place::leave));
    }

    #[test]
    fn the_owner_gets_in_while_others_take_every_place() {
        let places = Arc::new(Places::default());
        let mut others = Vec::new();
        for number in 0..IN_ALL {
            others.push(places.take(address(2 + number / PER_ADDRESS)));
        }
        let owner = places.take(address(1));
        // They go on, and only lose places to each other.
        for number in 0..IN_ALL {
            others.push(places.take(address(2 + number / PER_ADDRESS)));
        }
        assert_eq!(places.lock().connections.len(), IN_ALL);
        assert!(owner.leave());
    }

    #[test]
    fn a_place_is_free_again_afterwards() {
        let places = Arc::new(Places::default());
        let first = places.take(address(1));
        assert!(first.leave());
        assert!(!first.leave());
        drop(places.take(address(1)));
        assert!(places.lock().connections.is_empty());
    }
}
