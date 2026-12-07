//! Fault injection for simulated ports.

use std::sync::{Arc, Mutex, PoisonError};

use terrarover_core::ports::PortError;

/// Cause attached to the [`PortError::Communication`] produced by an injected fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("fault injected by the simulator")]
pub struct InjectedFault;

#[derive(Debug, Default)]
struct Plan {
    /// Number of calls checked so far.
    calls: u64,
    /// Calls with a number (1-based) at or above this value fail.
    fail_from: Option<u64>,
}

/// Makes a simulated port fail from its N-th call on, to test the safety rules.
///
/// Clones share the same plan: the test keeps one clone, the adapter another.
#[derive(Debug, Clone, Default)]
pub struct FaultInjector {
    plan: Arc<Mutex<Plan>>,
}

impl FaultInjector {
    /// Creates a healthy injector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the `n`-th call **from now** (1 = the next one) and every later
    /// call fail, until [`FaultInjector::heal`].
    pub fn fail_from_call(&self, n: u64) {
        let mut plan = self.lock();
        plan.fail_from = Some(plan.calls + n.max(1));
    }

    /// Makes every call fail from now on.
    pub fn fail_always(&self) {
        self.fail_from_call(1);
    }

    /// Stops injecting faults.
    pub fn heal(&self) {
        self.lock().fail_from = None;
    }

    /// Number of calls checked so far.
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.lock().calls
    }

    /// Counts one call and returns the injected error if it must fail.
    pub(crate) fn check(&self, device: &'static str) -> Result<(), PortError> {
        let mut plan = self.lock();
        plan.calls += 1;
        match plan.fail_from {
            Some(from) if plan.calls >= from => Err(PortError::Communication {
                device,
                cause: Box::new(InjectedFault),
            }),
            _ => Ok(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Plan> {
        // A panicking test thread must not hide the plan from the others.
        self.plan.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fails_from_the_requested_call_until_healed() {
        let faults = FaultInjector::new();
        assert!(faults.check("x").is_ok());
        faults.fail_from_call(2);
        assert!(faults.check("x").is_ok());
        assert!(faults.check("x").is_err());
        assert!(faults.check("x").is_err());
        faults.heal();
        assert!(faults.check("x").is_ok());
        assert_eq!(faults.calls(), 5);
    }

    #[test]
    fn injected_error_carries_the_cause() {
        let faults = FaultInjector::new();
        faults.fail_always();
        let err = faults.check("sim-drivetrain").unwrap_err();
        assert_eq!(err.device(), "sim-drivetrain");
        assert!(std::error::Error::source(&err).is_some());
    }
}
