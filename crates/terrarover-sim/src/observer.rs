//! Test observer recording every rover event.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use terrarover_core::event::{RoverEvent, RoverObserver, SafetyTrip};
use terrarover_core::state::RoverState;

/// [`RoverObserver`] that stores every event for later assertions.
///
/// Observer pattern: concrete observer. Clones share the same record, so the
/// test keeps one clone and subscribes another.
#[derive(Debug, Clone, Default)]
pub struct EventRecorder {
    events: Arc<Mutex<Vec<RoverEvent>>>,
}

impl EventRecorder {
    /// Creates an empty recorder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every event received so far.
    #[must_use]
    pub fn events(&self) -> Vec<RoverEvent> {
        self.lock().clone()
    }

    /// Forgets the events received so far.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Target states of every `StateChanged` event, in order.
    #[must_use]
    pub fn states(&self) -> Vec<RoverState> {
        self.lock()
            .iter()
            .filter_map(|e| match e {
                RoverEvent::StateChanged { to, .. } => Some(*to),
                _ => None,
            })
            .collect()
    }

    /// Every safety trip reported so far, in order.
    #[must_use]
    pub fn safety_trips(&self) -> Vec<SafetyTrip> {
        self.lock()
            .iter()
            .filter_map(|e| match e {
                RoverEvent::SafetyTripped(trip) => Some(*trip),
                _ => None,
            })
            .collect()
    }

    /// Number of events matching `predicate`.
    #[must_use]
    pub fn count(&self, predicate: impl Fn(&RoverEvent) -> bool) -> usize {
        self.lock().iter().filter(|e| predicate(e)).count()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<RoverEvent>> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RoverObserver for EventRecorder {
    fn on_event(&mut self, event: &RoverEvent) {
        self.lock().push(event.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terrarover_core::units::Timestamp;

    #[test]
    fn records_and_filters() {
        let recorder = EventRecorder::new();
        let mut handle = recorder.clone();
        handle.on_event(&RoverEvent::StateChanged {
            from: RoverState::Idle,
            to: RoverState::ShuttingDown,
            at: Timestamp::default(),
        });
        handle.on_event(&RoverEvent::SafetyTripped(SafetyTrip::LinkTimeout));
        assert_eq!(recorder.states(), [RoverState::ShuttingDown]);
        assert_eq!(recorder.safety_trips(), [SafetyTrip::LinkTimeout]);
        assert_eq!(recorder.count(|_| true), 2);
        recorder.clear();
        assert!(recorder.events().is_empty());
    }
}
