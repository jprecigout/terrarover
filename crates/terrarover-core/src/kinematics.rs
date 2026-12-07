//! Skid-steer kinematics: body-level requests to per-wheel power ratios.
//!
//! The kit has no steering: it turns by driving the left and right sides at
//! different powers ("skid steer", ADR 0010). All values are normalized power
//! ratios ([`Speed`]), not velocities.

use crate::command::DriveCommand;
use crate::ports::WheelSpeeds;
use crate::units::Speed;

/// Mixes a forward power and a rotation power into four wheel powers.
///
/// `left = throttle − turn`, `right = throttle + turn`: a positive `turn`
/// (counter-clockwise, i.e. to the left) slows the left side and speeds up the
/// right side. When one side exceeds full power, **both** sides are scaled
/// down by the same factor instead of being clipped independently, so that the
/// ratio between the sides — hence the curvature requested — is preserved.
#[must_use]
pub fn mix_arcade(throttle: Speed, turn: Speed) -> WheelSpeeds {
    let left = throttle.ratio() - turn.ratio();
    let right = throttle.ratio() + turn.ratio();
    let largest = left.abs().max(right.abs());
    let scale = if largest > 1.0 { 1.0 / largest } else { 1.0 };
    WheelSpeeds::sides(
        Speed::from_ratio_saturating(left * scale),
        Speed::from_ratio_saturating(right * scale),
    )
}

/// Converts any [`DriveCommand`] into wheel powers.
#[must_use]
pub fn to_wheels(command: DriveCommand) -> WheelSpeeds {
    match command {
        DriveCommand::Arcade { throttle, turn } => mix_arcade(throttle, turn),
        DriveCommand::Wheels(wheels) => wheels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(r: f32) -> Speed {
        Speed::from_ratio_saturating(r)
    }

    #[test]
    fn straight_line() {
        let w = mix_arcade(s(0.5), Speed::ZERO);
        assert_eq!(w, WheelSpeeds::sides(s(0.5), s(0.5)));
    }

    #[test]
    fn spin_in_place_to_the_left() {
        let w = mix_arcade(Speed::ZERO, s(0.4));
        assert_eq!(w, WheelSpeeds::sides(s(-0.4), s(0.4)));
    }

    #[test]
    fn saturation_preserves_ratio() {
        let w = mix_arcade(s(1.0), s(0.5));
        // left 0.5, right 1.5 → scaled by 1/1.5.
        assert!((w.front_left.ratio() - 1.0 / 3.0).abs() < 1e-6);
        assert!((w.front_right.ratio() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn wheels_command_passes_through() {
        let wheels = WheelSpeeds::sides(s(0.1), s(-0.2));
        assert_eq!(to_wheels(DriveCommand::Wheels(wheels)), wheels);
    }
}
