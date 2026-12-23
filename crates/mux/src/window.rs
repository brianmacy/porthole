//! Keeps one datagram of QUIC's congestion window free for keys and clicks. Priorities only decide what is sent next: once text or
//! pictures fill the window, even the most urgent stream waits for a confirmation, which takes a round trip.

use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use quinn::{
    Connection,
    congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig},
};

/// Says that something urgent is about to be written.
#[derive(Clone, Default)]
pub struct Urgent(Arc<AtomicBool>);

impl Urgent {
    /// That of `connection`, if it was set up with [`WithReserve`].
    pub fn on(connection: &Connection) -> Option<Self> {
        let reserved = connection.congestion_state().into_any();
        reserved.downcast::<Reserved>().ok().map(|it| it.urgent)
    }

    /// Opens the whole window until the next confirmation arrives.
    pub fn open(&self) {
        // The connection's lock, which the write that follows takes, puts them in order.
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Makes quinn use its usual controller, but with a reserve.
#[derive(Default)]
pub struct WithReserve(Arc<CubicConfig>);

impl ControllerFactory for WithReserve {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Reserved {
            inner: self.0.clone().build(now, mtu),
            mtu: mtu.into(),
            urgent: Urgent::default(),
        })
    }
}

struct Reserved {
    inner: Box<dyn Controller>,
    mtu: u64,
    urgent: Urgent,
}

impl Controller for Reserved {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest: Option<u64>,
    ) {
        self.urgent.0.store(false, Ordering::Relaxed);
        self.inner.on_end_acks(now, in_flight, app_limited, largest);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.mtu = mtu.into();
        self.inner.on_mtu_update(mtu);
    }

    /// Never more than quinn's own, and never less than the two datagrams that QUIC allows at least.
    fn window(&self) -> u64 {
        let whole = self.inner.window();
        if self.urgent.0.load(Ordering::Relaxed) {
            whole
        } else {
            whole.saturating_sub(self.mtu).max(whole.min(2 * self.mtu))
        }
    }

    fn metrics(&self) -> ControllerMetrics {
        self.inner.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            mtu: self.mtu,
            urgent: self.urgent.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_datagram_is_kept_for_what_is_urgent() {
        let mtu = 1200;
        let now = Instant::now();
        let mut window = Arc::new(WithReserve::default()).build(now, mtu);
        let mtu = u64::from(mtu);
        let whole = window.initial_window();
        assert_eq!(window.window(), whole - mtu);

        // Also after the connection has moved to another path.
        let copy = window.clone_box().into_any().downcast::<Reserved>();
        copy.ok().unwrap().urgent.open();
        assert_eq!(window.window(), whole);
        window.on_end_acks(now, 0, false, None);
        assert_eq!(window.window(), whole - mtu);

        // As small as it gets.
        window.on_congestion_event(now, now, true, mtu);
        assert_eq!(window.window(), 2 * mtu);
    }
}
