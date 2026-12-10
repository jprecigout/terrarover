//! Rover observers provided by the binary.
//!
//! Observer pattern (`docs/design-patterns.md` § 6): both types implement
//! [`RoverObserver`] and are subscribed to the
//! [`Rover`](terrarover_core::Rover) by the runtime. They are called
//! synchronously from the control loop, so neither ever blocks: logging is
//! cheap and the network relay uses `try_send` on a bounded queue.
//!
//! The [`IndicatorObserver`](terrarover_core::event::IndicatorObserver), sole
//! owner of the buzzer and LEDs (ADR 0012), comes from the core; the runtime
//! only builds and subscribes it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};

use terrarover_core::event::{RoverEvent, RoverObserver};

/// Writes rover events to the `tracing` log.
///
/// Observer pattern (concrete observer). Levels: safety trips and battery
/// alerts at `warn`, state changes at `info`, refused commands and request
/// outcomes at `debug`, telemetry at `trace`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LogObserver;

impl RoverObserver for LogObserver {
    fn on_event(&mut self, event: &RoverEvent) {
        match event {
            RoverEvent::StateChanged { from, to, .. } => {
                tracing::info!(?from, ?to, "state changed");
            }
            RoverEvent::SafetyTripped(trip) => tracing::warn!(?trip, "safety rule intervened"),
            RoverEvent::BatteryLow(voltage) => {
                tracing::warn!(millivolts = voltage.as_millivolts(), "battery low");
            }
            RoverEvent::CommandRejected { command, reason } => {
                tracing::debug!(?command, %reason, "command rejected");
            }
            RoverEvent::CommandOutcome { id, result } => {
                tracing::debug!(%id, ?result, "request outcome");
            }
            RoverEvent::Telemetry(telemetry) => tracing::trace!(?telemetry, "telemetry"),
            RoverEvent::IndicatorRequested(request) => {
                tracing::debug!(?request, "indicator requested");
            }
            other => tracing::debug!(event = ?other, "rover event"),
        }
    }
}

/// Selects the events a [`ChannelObserver`] relays to its adapter.
///
/// A plain function pointer rather than `Box<dyn Fn>`: a filter only looks at
/// the event (no captured state), and a pointer keeps the observer `Clone`
/// and `Debug` without any allocation.
pub type EventFilter = fn(&RoverEvent) -> bool;

/// Events used by the Freenove protocol: telemetry and battery alerts.
///
/// Cloning the other events would only fill the queue of the network thread.
#[must_use]
pub fn freenove_events(event: &RoverEvent) -> bool {
    matches!(event, RoverEvent::Telemetry(_) | RoverEvent::BatteryLow(_))
}

/// Events used by the TRP control session (ADR 0015 § 4): state changes,
/// telemetry, safety trips, battery alerts and request outcomes (ADR 0016).
#[must_use]
pub fn trp_events(event: &RoverEvent) -> bool {
    matches!(
        event,
        RoverEvent::StateChanged { .. }
            | RoverEvent::Telemetry(_)
            | RoverEvent::SafetyTripped(_)
            | RoverEvent::BatteryLow(_)
            | RoverEvent::CommandOutcome { .. }
    )
}

/// Relays rover events to one network thread without blocking.
///
/// Observer pattern (concrete observer). Each network adapter gets its own
/// observer, subscribed with `Rover::subscribe`, and its own [`EventFilter`]
/// (ADR 0015 § 9): only the events that adapter can use are cloned. Events
/// that do not fit in the bounded queue are dropped and counted: the control
/// loop must never wait for the network (ADR 0003).
#[derive(Debug, Clone)]
pub struct ChannelObserver {
    sender: SyncSender<RoverEvent>,
    filter: EventFilter,
    dropped: Arc<AtomicU64>,
}

impl ChannelObserver {
    /// Relays the events of the Freenove protocol ([`freenove_events`]) to
    /// `sender`.
    #[must_use]
    pub fn new(sender: SyncSender<RoverEvent>) -> Self {
        Self::with_filter(sender, freenove_events)
    }

    /// Relays to `sender` the events accepted by `filter`.
    #[must_use]
    pub fn with_filter(sender: SyncSender<RoverEvent>, filter: EventFilter) -> Self {
        Self {
            sender,
            filter,
            dropped: Arc::default(),
        }
    }

    /// Shared counter of the events dropped because the queue was full.
    #[must_use]
    pub fn dropped(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped)
    }
}

impl RoverObserver for ChannelObserver {
    fn on_event(&mut self, event: &RoverEvent) {
        if !(self.filter)(event) {
            return;
        }
        match self.sender.try_send(event.clone()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                // Log the first loss and then every 100th, not each one.
                if dropped % 100 == 1 {
                    tracing::debug!(dropped, "event queue full, events dropped");
                }
            }
            // No network thread (stopped): nothing to relay to.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;
    use terrarover_core::event::SafetyTrip;
    use terrarover_core::state::RoverState;
    use terrarover_core::units::{Timestamp, Voltage};

    #[test]
    fn relays_useful_events_and_counts_losses() {
        let (tx, rx) = sync_channel(1);
        let mut observer = ChannelObserver::new(tx);
        let dropped = observer.dropped();
        observer.on_event(&RoverEvent::SafetyTripped(SafetyTrip::LinkTimeout));
        observer.on_event(&RoverEvent::BatteryLow(Voltage::from_millivolts(6_700)));
        observer.on_event(&RoverEvent::BatteryLow(Voltage::from_millivolts(6_600)));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [RoverEvent::BatteryLow(Voltage::from_millivolts(6_700))]
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        drop(rx);
        // Never panics once the receiver is gone.
        observer.on_event(&RoverEvent::BatteryLow(Voltage::from_millivolts(6_500)));
    }

    #[test]
    fn custom_filter_selects_the_relayed_events() {
        let (tx, rx) = sync_channel(4);
        let mut observer =
            ChannelObserver::with_filter(tx, |event| matches!(event, RoverEvent::SafetyTripped(_)));
        observer.on_event(&RoverEvent::BatteryLow(Voltage::from_millivolts(6_700)));
        observer.on_event(&RoverEvent::SafetyTripped(SafetyTrip::LinkTimeout));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [RoverEvent::SafetyTripped(SafetyTrip::LinkTimeout)]
        );
    }

    #[test]
    fn log_observer_accepts_every_event() {
        let mut observer = LogObserver;
        observer.on_event(&RoverEvent::StateChanged {
            from: RoverState::Idle,
            to: RoverState::ShuttingDown,
            at: Timestamp::default(),
        });
        observer.on_event(&RoverEvent::SafetyTripped(SafetyTrip::LoopStalled));
    }
}
