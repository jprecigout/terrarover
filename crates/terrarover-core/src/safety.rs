//! Safety rules of the core: timeouts, speed governor, battery supervision and
//! the shared primitives of the loop watchdog.
//!
//! Everything here is pure logic driven by [`Timestamp`]s supplied by the
//! caller, so each rule is testable with constructed times. The loop-watchdog
//! primitives ([`TripFlag`], [`Heartbeat`], [`LoopWatchdog`]) are used by the
//! runtime and by the PCA9685 adapters; they are deliberately **not** part of
//! [`RoverPorts`](crate::rover::RoverPorts) (ADR 0011).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::config::BatteryConfig;
use crate::ports::WheelSpeeds;
use crate::units::{Speed, Timestamp, Voltage};

/// Expiry tracker for "something must happen at least every `timeout`" rules
/// (manual command timeout, link timeout).
///
/// A disarmed deadline never expires: the rule only applies once something
/// armed it (e.g. the first drive command).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadline {
    timeout: Duration,
    last_refresh: Option<Timestamp>,
}

impl Deadline {
    /// Creates a disarmed deadline.
    #[must_use]
    pub const fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            last_refresh: None,
        }
    }

    /// Arms (or re-arms) the deadline at `now`.
    pub fn refresh(&mut self, now: Timestamp) {
        self.last_refresh = Some(now);
    }

    /// Disarms the deadline.
    pub fn disarm(&mut self) {
        self.last_refresh = None;
    }

    /// Returns `true` once armed.
    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.last_refresh.is_some()
    }

    /// Returns `true` if armed and more than `timeout` elapsed since the last refresh.
    #[must_use]
    pub fn is_expired(&self, now: Timestamp) -> bool {
        self.last_refresh
            .is_some_and(|last| now.saturating_since(last) > self.timeout)
    }
}

/// Limits the wheel powers requested by a mode: maximum power and
/// acceleration ramp.
///
/// The power cap scales **all four wheels by the same factor** when one of
/// them exceeds `max_speed` (like `kinematics::mix_arcade`), so the ratio
/// between the sides — hence the curvature requested by a mode — is kept.
///
/// The ramp only applies when a wheel **gains** power. Braking, slowing down
/// and stopping are applied immediately: delaying a stop is never safer. A
/// direction reversal is treated as an immediate stop followed by an
/// acceleration from zero.
///
/// The ramp is applied wheel by wheel: while the wheels accelerate, those
/// with a smaller target reach it first, so the curvature may differ briefly
/// from the requested one. This is accepted: it lasts at most
/// `full_scale_ramp` and never increases power beyond the target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeedGovernor {
    max_speed: Speed,
    full_scale_ramp: Duration,
    last: WheelSpeeds,
}

impl SpeedGovernor {
    /// Creates a governor.
    ///
    /// - `max_speed`: largest magnitude allowed on any wheel (sign ignored).
    /// - `full_scale_ramp`: time needed to go from zero to full power;
    ///   [`Duration::ZERO`] disables the ramp.
    #[must_use]
    pub fn new(max_speed: Speed, full_scale_ramp: Duration) -> Self {
        Self {
            max_speed: Speed::from_ratio_saturating(max_speed.magnitude()),
            full_scale_ramp,
            last: WheelSpeeds::STOPPED,
        }
    }

    /// Returns the limited wheel powers for a cycle that lasted `elapsed`,
    /// and remembers them as the new starting point of the ramp.
    pub fn limit(&mut self, target: WheelSpeeds, elapsed: Duration) -> WheelSpeeds {
        // Allowed power gain during this cycle, as a fraction of full scale.
        let step = if self.full_scale_ramp.is_zero() {
            f32::INFINITY
        } else {
            elapsed.as_secs_f32() / self.full_scale_ramp.as_secs_f32()
        };
        let max = self.max_speed.ratio();
        let last = self.last.to_array();
        let wanted = target.to_array();
        // Proportional cap: clipping each wheel separately would flatten a
        // turn (e.g. 0.98/−0.49 → 0.8/−0.49) and change its curvature.
        let largest = wanted.iter().map(|s| s.magnitude()).fold(0.0, f32::max);
        let scale = if largest > max && largest > 0.0 {
            max / largest
        } else {
            1.0
        };
        let mut out = [Speed::ZERO; 4];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = Speed::from_ratio_saturating(limit_wheel(
                last[i].ratio(),
                wanted[i].ratio() * scale,
                max,
                step,
            ));
        }
        self.last = WheelSpeeds::from_array(out);
        self.last
    }

    /// Forgets the ramp history after the wheels were braked or cut externally.
    pub fn reset(&mut self) {
        self.last = WheelSpeeds::STOPPED;
    }

    /// Wheel powers returned by the last call to [`SpeedGovernor::limit`].
    #[must_use]
    pub const fn last(&self) -> WheelSpeeds {
        self.last
    }
}

/// Ramp logic for a single wheel, on raw ratios.
fn limit_wheel(last: f32, target: f32, max: f32, step: f32) -> f32 {
    let target = target.clamp(-max, max);
    let same_direction = target.signum() == last.signum();
    // Stopping or slowing down in the same direction: never delayed.
    if target == 0.0 || (same_direction && target.abs() <= last.abs()) {
        return target;
    }
    // Reversal: the deceleration part is immediate, then ramp from zero.
    let base = if last != 0.0 && !same_direction {
        0.0
    } else {
        last
    };
    let magnitude = (base.abs() + step).min(target.abs());
    target.signum() * magnitude
}

/// Number of samples of the battery median filter.
pub const BATTERY_FILTER_WINDOW: usize = 5;

/// Sliding median of the last [`BATTERY_FILTER_WINDOW`] battery readings.
///
/// A median (rather than a mean) ignores the short voltage sags caused by
/// motor inrush current, which would otherwise trigger false alarms.
/// Fixed-size storage: no allocation in the control loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BatteryFilter {
    samples: [Voltage; BATTERY_FILTER_WINDOW],
    len: usize,
    next: usize,
}

impl BatteryFilter {
    /// Creates an empty filter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a reading, evicting the oldest one when the window is full.
    pub fn push(&mut self, sample: Voltage) {
        self.samples[self.next] = sample;
        self.next = (self.next + 1) % BATTERY_FILTER_WINDOW;
        self.len = (self.len + 1).min(BATTERY_FILTER_WINDOW);
    }

    /// Returns the median of the stored readings, or `None` if empty.
    ///
    /// With an even number of samples the upper median is returned.
    #[must_use]
    pub fn median(&self) -> Option<Voltage> {
        if self.len == 0 {
            return None;
        }
        let mut sorted = self.samples;
        sorted[..self.len].sort_unstable();
        Some(sorted[self.len / 2])
    }
}

/// Battery level classification produced by [`BatteryGuard::assess`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BatteryLevel {
    /// At or above the warning threshold.
    Normal,
    /// Under the warning threshold (or under the critical one for less than the grace period).
    Low,
    /// Under the critical threshold for at least the grace period.
    Critical,
}

/// Result of one battery assessment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BatteryAssessment {
    /// Current level.
    pub level: BatteryLevel,
    /// `true` the first time the level drops under the warning threshold
    /// (re-armed once the voltage is back above warning + hysteresis), so the
    /// low-battery alert is emitted once instead of every second.
    pub newly_low: bool,
}

/// Battery thresholds with grace period and hysteresis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryGuard {
    config: BatteryConfig,
    below_critical_since: Option<Timestamp>,
    low_reported: bool,
}

impl BatteryGuard {
    /// Creates a guard from its thresholds.
    #[must_use]
    pub const fn new(config: BatteryConfig) -> Self {
        Self {
            config,
            below_critical_since: None,
            low_reported: false,
        }
    }

    /// Classifies the filtered voltage at `now`.
    ///
    /// The critical level requires the voltage to stay under the threshold
    /// for `critical_grace`, so a single bad window does not halt the rover.
    pub fn assess(&mut self, filtered: Voltage, now: Timestamp) -> BatteryAssessment {
        let critical = if filtered < self.config.critical {
            let since = *self.below_critical_since.get_or_insert(now);
            now.saturating_since(since) >= self.config.critical_grace
        } else {
            self.below_critical_since = None;
            false
        };

        let low = filtered < self.config.warning;
        let newly_low = low && !self.low_reported;
        if newly_low {
            self.low_reported = true;
        } else if filtered >= self.config.warning.saturating_add(self.config.hysteresis) {
            self.low_reported = false;
        }

        let level = if critical {
            BatteryLevel::Critical
        } else if low {
            BatteryLevel::Low
        } else {
            BatteryLevel::Normal
        };
        BatteryAssessment { level, newly_low }
    }

    /// Returns `true` if `filtered` is high enough to leave
    /// `Halted(BatteryCritical)`: critical threshold **plus** hysteresis.
    #[must_use]
    pub fn is_recovered(&self, filtered: Voltage) -> bool {
        filtered >= self.config.critical.saturating_add(self.config.hysteresis)
    }

    /// Returns `true` while the last assessed voltage was under the critical
    /// threshold (grace period running or elapsed).
    #[must_use]
    pub const fn is_below_critical(&self) -> bool {
        self.below_critical_since.is_some()
    }
}

/// Flag raised by the loop watchdog when it cuts the actuators.
///
/// Shared (`Arc`) by the supervisor (raises it), the PCA9685 adapters (check it
/// before every write) and the runtime (clears it once `Resume` is accepted
/// from `Halted(LoopStalled)`, before the next tick). It is deliberately not
/// part of `RoverPorts` (ADR 0011).
#[derive(Debug, Default)]
pub struct TripFlag {
    raised: AtomicBool,
    /// Incremented on every `raise`; lets adapters detect an external cut-off
    /// and invalidate their register cache.
    trips: AtomicU64,
}

impl TripFlag {
    /// Creates a lowered flag with a zero trip count.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the flag and increments the trip counter.
    ///
    /// `SeqCst`: the flag must be visible to the adapters before the
    /// supervisor issues the cut-off write. The flag is set before the
    /// counter so that an adapter seeing the new count also refuses to write.
    pub fn raise(&self) {
        self.raised.store(true, Ordering::SeqCst);
        self.trips.fetch_add(1, Ordering::SeqCst);
    }

    /// Lowers the flag.
    pub fn clear(&self) {
        self.raised.store(false, Ordering::SeqCst);
    }

    /// Returns `true` while the flag is raised.
    #[must_use]
    pub fn is_raised(&self) -> bool {
        self.raised.load(Ordering::SeqCst)
    }

    /// Number of times the flag has been raised since creation.
    #[must_use]
    pub fn trip_count(&self) -> u64 {
        self.trips.load(Ordering::SeqCst)
    }
}

/// Time of the last completed control cycle, written by the control thread.
///
/// Stored as nanoseconds since the clock origin **plus one** (`u64` covers
/// ~584 years), so that the value `0` means "never beaten". The supervisor
/// starts checking only after the first beat, so that a slow start-up
/// (`Rover::new`, hardware initialisation) does not trip it.
#[derive(Debug, Default)]
pub struct Heartbeat(AtomicU64);

impl Heartbeat {
    /// Creates a heartbeat that has not beaten yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a beat at `now`.
    pub fn beat(&self, now: Timestamp) {
        let nanos = u64::try_from(now.elapsed().as_nanos()).unwrap_or(u64::MAX - 1);
        // `Release` pairs with the `Acquire` load of the supervisor; no other
        // data is published through this value, so no stronger order is needed.
        self.0.store(nanos.saturating_add(1), Ordering::Release);
    }

    /// Returns the time of the last beat, or `None` before the first one.
    #[must_use]
    pub fn last(&self) -> Option<Timestamp> {
        match self.0.load(Ordering::Acquire) {
            0 => None,
            stored => Some(Timestamp::from_elapsed(Duration::from_nanos(stored - 1))),
        }
    }
}

/// Pure stall detection, testable with constructed timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopWatchdog {
    timeout: Duration,
}

impl LoopWatchdog {
    /// Creates a watchdog that fires when no beat happened for `timeout`.
    #[must_use]
    pub const fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    /// Returns `true` if `now - last_beat` exceeds the timeout.
    #[must_use]
    pub fn is_stalled(&self, now: Timestamp, last_beat: Timestamp) -> bool {
        now.saturating_since(last_beat) > self.timeout
    }

    /// Convenience over [`LoopWatchdog::is_stalled`] reading a [`Heartbeat`]:
    /// never stalled before the first beat.
    #[must_use]
    pub fn check(&self, now: Timestamp, heartbeat: &Heartbeat) -> bool {
        heartbeat
            .last()
            .is_some_and(|last| self.is_stalled(now, last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Timestamp {
        Timestamp::from_elapsed(Duration::from_millis(v))
    }
    fn s(r: f32) -> Speed {
        Speed::from_ratio_saturating(r)
    }
    fn mv(v: u32) -> Voltage {
        Voltage::from_millivolts(v)
    }

    #[test]
    fn deadline_expires_only_when_armed() {
        let mut d = Deadline::new(Duration::from_millis(500));
        assert!(!d.is_expired(ms(10_000)));
        d.refresh(ms(1000));
        assert!(d.is_armed());
        assert!(!d.is_expired(ms(1500)));
        assert!(d.is_expired(ms(1501)));
        d.disarm();
        assert!(!d.is_expired(ms(5000)));
    }

    #[test]
    fn governor_caps_and_ramps_up() {
        let mut g = SpeedGovernor::new(s(0.8), Duration::from_millis(500));
        let target = WheelSpeeds::sides(s(1.0), s(1.0));
        // 50 ms on a 500 ms full-scale ramp → +0.1 per cycle.
        let first = g.limit(target, Duration::from_millis(50));
        assert!((first.front_left.ratio() - 0.1).abs() < 1e-6);
        for _ in 0..20 {
            g.limit(target, Duration::from_millis(50));
        }
        assert!((g.last().front_left.ratio() - 0.8).abs() < 1e-6);
    }

    #[test]
    fn governor_never_delays_braking() {
        let mut g = SpeedGovernor::new(s(1.0), Duration::from_millis(500));
        for _ in 0..20 {
            g.limit(
                WheelSpeeds::sides(s(0.6), s(0.6)),
                Duration::from_millis(50),
            );
        }
        let slowed = g.limit(
            WheelSpeeds::sides(s(0.2), s(0.0)),
            Duration::from_millis(50),
        );
        assert_eq!(slowed, WheelSpeeds::sides(s(0.2), s(0.0)));
    }

    #[test]
    fn governor_reversal_stops_then_ramps() {
        let mut g = SpeedGovernor::new(s(1.0), Duration::from_millis(500));
        for _ in 0..20 {
            g.limit(
                WheelSpeeds::sides(s(0.6), s(0.6)),
                Duration::from_millis(50),
            );
        }
        let reversed = g.limit(
            WheelSpeeds::sides(s(-0.6), s(-0.6)),
            Duration::from_millis(50),
        );
        assert!((reversed.front_left.ratio() + 0.1).abs() < 1e-6);
    }

    #[test]
    fn governor_without_ramp_and_reset() {
        let mut g = SpeedGovernor::new(s(-0.5), Duration::ZERO);
        let out = g.limit(WheelSpeeds::sides(s(0.9), s(-0.9)), Duration::ZERO);
        assert_eq!(out, WheelSpeeds::sides(s(0.5), s(-0.5)));
        g.reset();
        assert_eq!(g.last(), WheelSpeeds::STOPPED);
    }

    #[test]
    fn governor_cap_preserves_curvature() {
        let mut g = SpeedGovernor::new(s(0.8), Duration::ZERO);
        // Line-following sharp turn: outer 0.98, inner −0.49 (ratio −0.5).
        let out = g.limit(WheelSpeeds::sides(s(-0.49), s(0.98)), Duration::ZERO);
        assert!((out.front_right.ratio() - 0.8).abs() < 1e-6);
        assert!((out.front_left.ratio() + 0.4).abs() < 1e-6);
        assert!((out.front_left.ratio() / out.front_right.ratio() + 0.5).abs() < 1e-6);
    }

    #[test]
    fn battery_median_ignores_sags() {
        let mut f = BatteryFilter::new();
        assert_eq!(f.median(), None);
        for v in [7400, 7400, 5000, 7390, 7410] {
            f.push(mv(v));
        }
        assert_eq!(f.median(), Some(mv(7400)));
        // Window slides: three low samples now dominate.
        for v in [6000, 6000, 6000] {
            f.push(mv(v));
        }
        assert_eq!(f.median(), Some(mv(6000)));
    }

    fn battery_config() -> BatteryConfig {
        BatteryConfig {
            period: Duration::from_secs(1),
            warning: mv(6800),
            critical: mv(6400),
            hysteresis: mv(200),
            critical_grace: Duration::from_secs(3),
        }
    }

    #[test]
    fn battery_guard_low_once_and_critical_after_grace() {
        let mut g = BatteryGuard::new(battery_config());
        assert_eq!(g.assess(mv(7400), ms(0)).level, BatteryLevel::Normal);
        let a = g.assess(mv(6700), ms(1000));
        assert_eq!(a.level, BatteryLevel::Low);
        assert!(a.newly_low);
        assert!(!g.assess(mv(6700), ms(2000)).newly_low);
        // Under critical, but grace not elapsed yet.
        assert_eq!(g.assess(mv(6300), ms(3000)).level, BatteryLevel::Low);
        assert_eq!(g.assess(mv(6300), ms(6000)).level, BatteryLevel::Critical);
        assert!(!g.is_recovered(mv(6500)));
        assert!(g.is_recovered(mv(6600)));
    }

    #[test]
    fn battery_guard_rearms_low_alert_with_hysteresis() {
        let mut g = BatteryGuard::new(battery_config());
        assert!(g.assess(mv(6700), ms(0)).newly_low);
        // Back above warning but within hysteresis: not re-armed.
        g.assess(mv(6900), ms(1000));
        assert!(!g.assess(mv(6700), ms(2000)).newly_low);
        g.assess(mv(7000), ms(3000));
        assert!(g.assess(mv(6700), ms(4000)).newly_low);
    }

    #[test]
    fn trip_flag_counts_trips() {
        let flag = TripFlag::new();
        assert!(!flag.is_raised());
        flag.raise();
        flag.raise();
        assert!(flag.is_raised());
        assert_eq!(flag.trip_count(), 2);
        flag.clear();
        assert!(!flag.is_raised());
        assert_eq!(flag.trip_count(), 2);
    }

    #[test]
    fn heartbeat_and_watchdog() {
        let hb = Heartbeat::new();
        let wd = LoopWatchdog::new(Duration::from_millis(250));
        assert_eq!(hb.last(), None);
        assert!(!wd.check(ms(10_000), &hb), "no beat yet: never stalled");
        hb.beat(ms(0));
        assert_eq!(hb.last(), Some(ms(0)));
        assert!(!wd.check(ms(250), &hb));
        assert!(wd.check(ms(251), &hb));
        assert!(wd.is_stalled(ms(400), ms(100)));
        assert!(!wd.is_stalled(ms(100), ms(400)));
    }
}
