//! Rover lifecycle state machine.
//!
//! State pattern (enum flavour, see `docs/design-patterns.md` § 4): the
//! lifecycle is a plain [`RoverState`] enum and every transition goes through
//! the pure function [`RoverState::on`]. Side effects (braking, mode creation,
//! events) are performed by the [`Rover`](crate::rover::Rover) facade
//! according to the returned [`Transition`], which keeps this module free of
//! I/O and exhaustively testable.

use crate::command::{CommandRejected, ModeKind};

/// Why the rover refuses to move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HaltReason {
    /// Operator-requested emergency stop.
    EmergencyStop,
    /// An actuator failed or a sensor failed repeatedly.
    Fault,
    /// Filtered battery voltage under the critical threshold.
    BatteryCritical,
    /// The loop watchdog fired and cut the actuators.
    LoopStalled,
}

/// Rover lifecycle (State pattern, enum flavour).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RoverState {
    /// Actuators being put in a safe position.
    Booting,
    /// Safe and stationary, waiting for orders.
    Idle,
    /// Driving with the given mode.
    Active(ModeKind),
    /// Stopped until `Resume` and the cause has cleared.
    Halted(HaltReason),
    /// Final safe-state sequence in progress.
    ShuttingDown,
}

/// Input of the state machine, derived by the facade from commands and safety rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Trigger {
    /// Actuators reached their safe initial position (end of `Rover::new`).
    Initialized,
    /// The operator selected a mode.
    ModeRequested(ModeKind),
    /// The operator sent a drive command (always leads to manual mode).
    DriveRequested,
    /// The operator asked to stop driving.
    StopRequested,
    /// The operator link was lost (explicit `LinkLost` or link timeout).
    LinkLost,
    /// No fresh drive command within the manual command timeout.
    CommandTimeout,
    /// A halting condition was detected (emergency stop, fault, battery).
    ///
    /// [`HaltReason::LoopStalled`] is accepted here too but the facade uses
    /// [`Trigger::WatchdogTripped`], which has priority rules of its own.
    Halt(HaltReason),
    /// The loop watchdog cut the actuators.
    WatchdogTripped,
    /// The operator asked to leave the halted state; `cause_cleared` is
    /// evaluated by the facade (battery hysteresis, test brake…).
    Resume {
        /// Whether the halt cause is gone.
        cause_cleared: bool,
    },
    /// Final shutdown requested.
    Shutdown,
}

/// Outcome of [`RoverState::on`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transition {
    /// The trigger is accepted and the state becomes the given one.
    ///
    /// The target may equal the current state for `Active(k) → Active(k)`;
    /// the facade then keeps the running mode.
    To(RoverState),
    /// The trigger is accepted (or harmlessly ignored) without state change.
    Stay,
    /// The trigger is refused in the current state.
    Rejected(CommandRejected),
}

impl RoverState {
    /// Pure transition function of the rover state machine.
    ///
    /// Rules worth noting (see `docs/architecture.md` § 8):
    /// - a drive request always leads to [`ModeKind::Manual`];
    /// - in `Halted`, only `Resume` (if the cause cleared), `Shutdown` and
    ///   `WatchdogTripped` change the state; a new halt reason does **not**
    ///   replace the current one, so the first cause must be cleared;
    /// - `WatchdogTripped` overrides every other halt reason (otherwise a
    ///   `Fault` caused by a write refused during the cut-off could never be
    ///   resumed) and is ignored while shutting down;
    /// - `ShuttingDown` is final.
    #[must_use]
    pub fn on(self, trigger: Trigger) -> Transition {
        use Transition::{Rejected, Stay, To};
        let not_allowed = Rejected(CommandRejected::NotAllowedInState);

        match self {
            RoverState::Booting => match trigger {
                Trigger::Initialized => To(RoverState::Idle),
                Trigger::Halt(reason) => To(RoverState::Halted(reason)),
                Trigger::WatchdogTripped => To(RoverState::Halted(HaltReason::LoopStalled)),
                Trigger::Shutdown => To(RoverState::ShuttingDown),
                Trigger::ModeRequested(_)
                | Trigger::DriveRequested
                | Trigger::StopRequested
                | Trigger::LinkLost
                | Trigger::CommandTimeout
                | Trigger::Resume { .. } => not_allowed,
            },
            RoverState::Idle => match trigger {
                Trigger::ModeRequested(kind) => To(RoverState::Active(kind)),
                Trigger::DriveRequested => To(RoverState::Active(ModeKind::Manual)),
                // Already stopped: stopping again is harmless.
                Trigger::StopRequested | Trigger::LinkLost | Trigger::CommandTimeout => Stay,
                Trigger::Halt(reason) => To(RoverState::Halted(reason)),
                Trigger::WatchdogTripped => To(RoverState::Halted(HaltReason::LoopStalled)),
                Trigger::Shutdown => To(RoverState::ShuttingDown),
                Trigger::Initialized | Trigger::Resume { .. } => not_allowed,
            },
            RoverState::Active(_) => match trigger {
                Trigger::ModeRequested(kind) => To(RoverState::Active(kind)),
                Trigger::DriveRequested => To(RoverState::Active(ModeKind::Manual)),
                Trigger::StopRequested | Trigger::LinkLost | Trigger::CommandTimeout => {
                    To(RoverState::Idle)
                }
                Trigger::Halt(reason) => To(RoverState::Halted(reason)),
                Trigger::WatchdogTripped => To(RoverState::Halted(HaltReason::LoopStalled)),
                Trigger::Shutdown => To(RoverState::ShuttingDown),
                Trigger::Initialized | Trigger::Resume { .. } => not_allowed,
            },
            RoverState::Halted(reason) => match trigger {
                Trigger::Resume {
                    cause_cleared: true,
                } => To(RoverState::Idle),
                Trigger::Resume {
                    cause_cleared: false,
                } => Rejected(CommandRejected::HaltCauseActive),
                Trigger::WatchdogTripped if reason == HaltReason::LoopStalled => Stay,
                Trigger::WatchdogTripped => To(RoverState::Halted(HaltReason::LoopStalled)),
                // The first halt cause is kept until it is resumed.
                Trigger::Halt(_)
                | Trigger::StopRequested
                | Trigger::LinkLost
                | Trigger::CommandTimeout => Stay,
                Trigger::Shutdown => To(RoverState::ShuttingDown),
                Trigger::Initialized | Trigger::ModeRequested(_) | Trigger::DriveRequested => {
                    not_allowed
                }
            },
            RoverState::ShuttingDown => match trigger {
                Trigger::Shutdown
                | Trigger::WatchdogTripped
                | Trigger::Halt(_)
                | Trigger::StopRequested
                | Trigger::LinkLost
                | Trigger::CommandTimeout => Stay,
                Trigger::Initialized
                | Trigger::ModeRequested(_)
                | Trigger::DriveRequested
                | Trigger::Resume { .. } => not_allowed,
            },
        }
    }

    /// Returns the active mode, if the rover is driving.
    #[must_use]
    pub fn active_mode(self) -> Option<ModeKind> {
        match self {
            RoverState::Active(kind) => Some(kind),
            _ => None,
        }
    }

    /// Returns `true` in `Halted`, whatever the reason.
    #[must_use]
    pub fn is_halted(self) -> bool {
        matches!(self, RoverState::Halted(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Transition::{Rejected, Stay, To};

    const MODES: [ModeKind; 4] = [
        ModeKind::Manual,
        ModeKind::ObstacleAvoidance,
        ModeKind::LineFollowing,
        ModeKind::LightFollowing,
    ];
    const REASONS: [HaltReason; 4] = [
        HaltReason::EmergencyStop,
        HaltReason::Fault,
        HaltReason::BatteryCritical,
        HaltReason::LoopStalled,
    ];

    fn all_states() -> Vec<RoverState> {
        let mut states = vec![
            RoverState::Booting,
            RoverState::Idle,
            RoverState::ShuttingDown,
        ];
        states.extend(MODES.iter().map(|&k| RoverState::Active(k)));
        states.extend(REASONS.iter().map(|&r| RoverState::Halted(r)));
        states
    }

    fn all_triggers() -> Vec<Trigger> {
        let mut triggers = vec![
            Trigger::Initialized,
            Trigger::DriveRequested,
            Trigger::StopRequested,
            Trigger::LinkLost,
            Trigger::CommandTimeout,
            Trigger::WatchdogTripped,
            Trigger::Resume {
                cause_cleared: true,
            },
            Trigger::Resume {
                cause_cleared: false,
            },
            Trigger::Shutdown,
        ];
        triggers.extend(MODES.iter().map(|&k| Trigger::ModeRequested(k)));
        triggers.extend(REASONS.iter().map(|&r| Trigger::Halt(r)));
        triggers
    }

    /// Reference table, written independently from `on` to cross-check it on
    /// every (state, trigger) pair.
    fn expected(state: RoverState, trigger: Trigger) -> Transition {
        let not_allowed = Rejected(CommandRejected::NotAllowedInState);
        match (state, trigger) {
            (RoverState::ShuttingDown, Trigger::Shutdown) => Stay,
            (_, Trigger::Shutdown) => To(RoverState::ShuttingDown),
            (RoverState::ShuttingDown, Trigger::WatchdogTripped | Trigger::Halt(_)) => Stay,
            (RoverState::Halted(HaltReason::LoopStalled), Trigger::WatchdogTripped) => Stay,
            (_, Trigger::WatchdogTripped) => To(RoverState::Halted(HaltReason::LoopStalled)),
            (RoverState::Halted(_), Trigger::Halt(_)) => Stay,
            (_, Trigger::Halt(r)) => To(RoverState::Halted(r)),
            (RoverState::Booting, Trigger::Initialized) => To(RoverState::Idle),
            (RoverState::Booting, _) => not_allowed,
            (_, Trigger::Initialized) => not_allowed,
            (
                RoverState::Halted(_),
                Trigger::Resume {
                    cause_cleared: true,
                },
            ) => To(RoverState::Idle),
            (
                RoverState::Halted(_),
                Trigger::Resume {
                    cause_cleared: false,
                },
            ) => Rejected(CommandRejected::HaltCauseActive),
            (_, Trigger::Resume { .. }) => not_allowed,
            (RoverState::Active(_), Trigger::StopRequested | Trigger::LinkLost) => {
                To(RoverState::Idle)
            }
            (RoverState::Active(_), Trigger::CommandTimeout) => To(RoverState::Idle),
            (_, Trigger::StopRequested | Trigger::LinkLost | Trigger::CommandTimeout) => Stay,
            (RoverState::Idle | RoverState::Active(_), Trigger::ModeRequested(k)) => {
                To(RoverState::Active(k))
            }
            (RoverState::Idle | RoverState::Active(_), Trigger::DriveRequested) => {
                To(RoverState::Active(ModeKind::Manual))
            }
            (_, Trigger::ModeRequested(_) | Trigger::DriveRequested) => not_allowed,
        }
    }

    #[test]
    fn transition_table_is_exhaustive() {
        let mut checked = 0;
        for state in all_states() {
            for trigger in all_triggers() {
                assert_eq!(
                    state.on(trigger),
                    expected(state, trigger),
                    "state {state:?}, trigger {trigger:?}"
                );
                checked += 1;
            }
        }
        // 11 states × 17 triggers.
        assert_eq!(checked, 11 * 17);
    }

    #[test]
    fn watchdog_overrides_any_halt_reason() {
        for reason in [
            HaltReason::Fault,
            HaltReason::EmergencyStop,
            HaltReason::BatteryCritical,
        ] {
            assert_eq!(
                RoverState::Halted(reason).on(Trigger::WatchdogTripped),
                To(RoverState::Halted(HaltReason::LoopStalled))
            );
        }
    }

    #[test]
    fn drive_always_returns_to_manual() {
        assert_eq!(
            RoverState::Active(ModeKind::LineFollowing).on(Trigger::DriveRequested),
            To(RoverState::Active(ModeKind::Manual))
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(
            RoverState::Active(ModeKind::Manual).active_mode(),
            Some(ModeKind::Manual)
        );
        assert_eq!(RoverState::Idle.active_mode(), None);
        assert!(RoverState::Halted(HaltReason::Fault).is_halted());
        assert!(!RoverState::Idle.is_halted());
    }
}
