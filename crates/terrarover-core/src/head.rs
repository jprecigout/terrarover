//! Pan/tilt head: software limits and single ownership.
//!
//! The range finder is mounted on the pan servo (`docs/materiel.md` § 4.3), so
//! the head is a shared resource between the operator (camera framing) and
//! the obstacle-avoidance mode (scanning). [`HeadController`] gives it exactly
//! one owner at a time (`docs/architecture.md` § 6).

use crate::command::{CommandRejected, HeadPose};
use crate::units::Angle;

/// Software limits applied on top of the adapter calibration.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct HeadLimits {
    /// Lowest pan angle (rightmost).
    pub pan_min: Angle,
    /// Highest pan angle (leftmost).
    pub pan_max: Angle,
    /// Lowest tilt angle.
    pub tilt_min: Angle,
    /// Highest tilt angle.
    pub tilt_max: Angle,
}

impl Default for HeadLimits {
    /// Limits of the reference configuration (`docs/architecture.md` § 12).
    fn default() -> Self {
        Self {
            pan_min: Angle::new_unchecked(-80.0),
            pan_max: Angle::new_unchecked(80.0),
            tilt_min: Angle::new_unchecked(-20.0),
            tilt_max: Angle::new_unchecked(70.0),
        }
    }
}

impl HeadLimits {
    /// Clamps both axes of `pose` into the limits.
    #[must_use]
    pub fn clamp(&self, pose: HeadPose) -> HeadPose {
        HeadPose {
            pan: pose.pan.clamp(self.pan_min, self.pan_max),
            tilt: pose.tilt.clamp(self.tilt_min, self.tilt_max),
        }
    }

    /// Returns `true` if each minimum is not above its maximum and the center is reachable.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.pan_min <= Angle::CENTER
            && Angle::CENTER <= self.pan_max
            && self.tilt_min <= Angle::CENTER
            && Angle::CENTER <= self.tilt_max
    }
}

/// Who currently drives the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeadOwner {
    /// The operator (`Command::PointHead`).
    Operator,
    /// The active driving mode (its `controls_head()` returns `true`).
    Mode,
}

/// Keeps the head target, its owner and what was last written to the servos.
///
/// It never touches the servos itself: the facade asks for
/// [`HeadController::pending`] during `tick` and reports the write back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadController {
    limits: HeadLimits,
    owner: HeadOwner,
    target: HeadPose,
    written: Option<HeadPose>,
}

impl HeadController {
    /// Creates a controller owned by the operator, targeting the center.
    #[must_use]
    pub fn new(limits: HeadLimits) -> Self {
        Self {
            limits,
            owner: HeadOwner::Operator,
            target: HeadPose::CENTER,
            written: None,
        }
    }

    /// Current owner.
    #[must_use]
    pub const fn owner(&self) -> HeadOwner {
        self.owner
    }

    /// Changes the owner. Handing the head back from a mode to the operator
    /// re-centers it, so the operator never inherits a scan position.
    pub fn set_owner(&mut self, owner: HeadOwner) {
        if self.owner == HeadOwner::Mode && owner == HeadOwner::Operator {
            self.target = HeadPose::CENTER;
        }
        self.owner = owner;
    }

    /// Operator request.
    ///
    /// # Errors
    /// Returns [`CommandRejected::HeadBusy`] while a mode owns the head.
    pub fn request_operator(&mut self, pose: HeadPose) -> Result<(), CommandRejected> {
        match self.owner {
            HeadOwner::Operator => {
                self.target = self.limits.clamp(pose);
                Ok(())
            }
            HeadOwner::Mode => Err(CommandRejected::HeadBusy),
        }
    }

    /// Mode request; ignored unless the mode owns the head.
    pub fn request_mode(&mut self, pose: HeadPose) {
        if self.owner == HeadOwner::Mode {
            self.target = self.limits.clamp(pose);
        }
    }

    /// Forces the target back to the center (shutdown, reset).
    pub fn center(&mut self) {
        self.target = HeadPose::CENTER;
    }

    /// Current (clamped) target.
    #[must_use]
    pub const fn target(&self) -> HeadPose {
        self.target
    }

    /// Pose that still has to be written to the servos, if any.
    #[must_use]
    pub fn pending(&self) -> Option<HeadPose> {
        (self.written != Some(self.target)).then_some(self.target)
    }

    /// Records that `pose` was successfully written.
    pub fn mark_written(&mut self, pose: HeadPose) {
        self.written = Some(pose);
    }

    /// Forgets what was written (servos released or cut externally), so the
    /// next [`HeadController::pending`] call asks for a rewrite.
    pub fn invalidate(&mut self) {
        self.written = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(pan: f32, tilt: f32) -> HeadPose {
        HeadPose {
            pan: Angle::from_degrees(pan).unwrap(),
            tilt: Angle::from_degrees(tilt).unwrap(),
        }
    }

    #[test]
    fn operator_requests_are_clamped() {
        let mut head = HeadController::new(HeadLimits::default());
        head.request_operator(pose(120.0, -50.0)).unwrap();
        assert_eq!(head.target(), pose(80.0, -20.0));
    }

    #[test]
    fn mode_ownership_blocks_operator_and_recenters_on_release() {
        let mut head = HeadController::new(HeadLimits::default());
        head.set_owner(HeadOwner::Mode);
        assert_eq!(
            head.request_operator(pose(10.0, 0.0)),
            Err(CommandRejected::HeadBusy)
        );
        head.request_mode(pose(60.0, 0.0));
        assert_eq!(head.target(), pose(60.0, 0.0));
        head.set_owner(HeadOwner::Operator);
        assert_eq!(head.target(), HeadPose::CENTER);
        // Mode requests are ignored once the operator owns the head.
        head.request_mode(pose(-60.0, 0.0));
        assert_eq!(head.target(), HeadPose::CENTER);
    }

    #[test]
    fn pending_tracks_writes() {
        let mut head = HeadController::new(HeadLimits::default());
        assert_eq!(head.pending(), Some(HeadPose::CENTER));
        head.mark_written(HeadPose::CENTER);
        assert_eq!(head.pending(), None);
        head.invalidate();
        assert_eq!(head.pending(), Some(HeadPose::CENTER));
    }

    #[test]
    fn limits_validity() {
        assert!(HeadLimits::default().is_valid());
        let bad = HeadLimits {
            pan_min: Angle::from_degrees(10.0).unwrap(),
            ..HeadLimits::default()
        };
        assert!(!bad.is_valid());
    }
}
