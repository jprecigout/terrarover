//! Simulated 2D world feeding the simulated sensors from the simulated motors.
//!
//! Units: positions and lengths in **meters**, headings and angles in
//! **radians** (counter-clockwise from the +x axis), ground speed in m/s.
//! The physics is deliberately simple (kinematic skid steer, no inertia):
//! the goal is to exercise the core logic, not to predict the real rover.
//!
//! The world is advanced lazily: every adapter call first integrates the
//! motion from the last update to the current [`ManualClock`] time, using the
//! wheel outputs that were physically applied in between.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use terrarover_core::event::IndicatorPorts;
use terrarover_core::ports::{Clock, LightReading, LineReading};
use terrarover_core::rover::RoverPorts;
use terrarover_core::safety::TripFlag;
use terrarover_core::units::{Angle, Distance, Speed, Timestamp, Voltage};

use crate::actuators::{
    BoardSnapshot, ServoOutput, SimBuzzer, SimDrivetrain, SimEmergencyStop, SimLedStrip, SimServo,
    WheelOutput,
};
use crate::camera::SimCamera;
use crate::clock::ManualClock;
use crate::sensors::{SimBatteryMonitor, SimDistanceSensor, SimLightSensor, SimLineSensor};

/// Point of the world plane, in meters.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    /// Abscissa, in meters.
    pub x: f32,
    /// Ordinate, in meters.
    pub y: f32,
}

impl Point {
    /// Creates a point from coordinates in meters.
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn sub(self, other: Point) -> Point {
        Point::new(self.x - other.x, self.y - other.y)
    }

    fn add_scaled(self, dir: Point, k: f32) -> Point {
        Point::new(self.x + dir.x * k, self.y + dir.y * k)
    }

    fn dot(self, other: Point) -> f32 {
        self.x * other.x + self.y * other.y
    }

    fn cross(self, other: Point) -> f32 {
        self.x * other.y - self.y * other.x
    }

    fn length(self) -> f32 {
        self.dot(self).sqrt()
    }
}

/// Position and orientation of the rover.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pose {
    /// Center of the rover, in meters.
    pub position: Point,
    /// Heading in radians, counter-clockwise from +x.
    pub heading: f32,
}

impl Pose {
    /// Creates a pose from coordinates in meters and a heading in radians.
    #[must_use]
    pub const fn new(x: f32, y: f32, heading: f32) -> Self {
        Self {
            position: Point::new(x, y),
            heading,
        }
    }

    /// Converts a point given in the rover frame (`forward`, `left`, meters)
    /// into world coordinates.
    fn to_world(self, forward: f32, left: f32) -> Point {
        let (sin, cos) = self.heading.sin_cos();
        Point::new(
            self.position.x + forward * cos - left * sin,
            self.position.y + forward * sin + left * cos,
        )
    }
}

/// Straight segment between two points (walls, line pieces).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Segment {
    a: Point,
    b: Point,
}

impl Segment {
    /// Shortest distance from `p` to the segment.
    fn distance_to(self, p: Point) -> f32 {
        let ab = self.b.sub(self.a);
        let len2 = ab.dot(ab);
        let t = if len2 == 0.0 {
            0.0
        } else {
            (p.sub(self.a).dot(ab) / len2).clamp(0.0, 1.0)
        };
        p.sub(self.a.add_scaled(ab, t)).length()
    }

    /// Distance along the ray `origin + t·dir` (`dir` unit) to the segment, if hit.
    fn ray_hit(self, origin: Point, dir: Point) -> Option<f32> {
        let seg = self.b.sub(self.a);
        let denom = dir.cross(seg);
        if denom.abs() < 1e-9 {
            return None; // parallel
        }
        let to_a = self.a.sub(origin);
        let t = to_a.cross(seg) / denom;
        let u = to_a.cross(dir) / denom;
        (t >= 0.0 && (0.0..=1.0).contains(&u)).then_some(t)
    }
}

/// Physical parameters of the simulated rover.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimParams {
    /// Ground speed at full power, in m/s.
    pub max_ground_speed: f32,
    /// Distance between left and right wheels, in meters.
    pub track_width: f32,
    /// Radius of the body used for collisions, in meters.
    pub body_radius: f32,
    /// Distance from the center to the line sensors, forward, in meters.
    pub line_sensor_forward: f32,
    /// Lateral spacing between two adjacent line sensors, in meters.
    pub line_sensor_spacing: f32,
    /// Width of the line on the floor, in meters.
    pub line_width: f32,
    /// Lateral offset of each photoresistor, in meters.
    pub light_sensor_offset: f32,
    /// Range finder maximum range.
    pub max_range: Distance,
}

impl Default for SimParams {
    fn default() -> Self {
        Self {
            max_ground_speed: 0.5,
            track_width: 0.15,
            body_radius: 0.1,
            line_sensor_forward: 0.1,
            line_sensor_spacing: 0.02,
            line_width: 0.02,
            light_sensor_offset: 0.05,
            max_range: Distance::from_cm(300),
        }
    }
}

/// Integration sub-step: small enough for the curvature of a 50 ms cycle.
const SUB_STEP: Duration = Duration::from_millis(5);

/// Mutable state of the world, shared by every adapter.
#[derive(Debug)]
pub(crate) struct WorldState {
    pub(crate) pose: Pose,
    pub(crate) board: BoardSnapshot,
    pub(crate) battery: Voltage,
    pub(crate) collisions: u32,
    last_update: Timestamp,
    walls: Vec<Segment>,
    line: Vec<Segment>,
    light: Option<Point>,
    pub(crate) params: SimParams,
}

impl WorldState {
    /// Integrates the rover motion up to `now` with the current wheel outputs.
    fn sync(&mut self, now: Timestamp) {
        let mut remaining = now.saturating_since(self.last_update);
        self.last_update = now;
        let (left, right) = self.side_powers();
        if left == 0.0 && right == 0.0 {
            return;
        }
        let p = self.params;
        // Skid steer: linear speed from the mean, rotation from the difference.
        let v = (left + right) / 2.0 * p.max_ground_speed;
        let omega = (right - left) * p.max_ground_speed / p.track_width;
        while !remaining.is_zero() {
            let dt = remaining.min(SUB_STEP);
            remaining -= dt;
            let dt = dt.as_secs_f32();
            let heading = self.pose.heading + omega * dt;
            let dir = Point::new(heading.cos(), heading.sin());
            let next = self.pose.position.add_scaled(dir, v * dt);
            self.pose.heading = heading;
            if self
                .walls
                .iter()
                .any(|w| w.distance_to(next) < p.body_radius)
            {
                // Blocked by a wall: the rover stays in place (wheels slip).
                self.collisions += 1;
            } else {
                self.pose.position = next;
            }
        }
    }

    /// Mean power of each side; braked and coasting wheels contribute nothing.
    fn side_powers(&self) -> (f32, f32) {
        let power = |w: WheelOutput| match w {
            WheelOutput::Driven(speed) => speed.ratio(),
            WheelOutput::Braked | WheelOutput::Coasting => 0.0,
        };
        let w = self.board.wheels;
        (
            (power(w[0]) + power(w[1])) / 2.0,
            (power(w[2]) + power(w[3])) / 2.0,
        )
    }

    /// Range finder measurement along the head direction.
    pub(crate) fn measure_distance(&self) -> Option<Distance> {
        let pan = match self.board.pan {
            ServoOutput::Holding(angle) => angle,
            ServoOutput::Released => Angle::CENTER,
        };
        let heading = self.pose.heading + pan.degrees().to_radians();
        let dir = Point::new(heading.cos(), heading.sin());
        let nearest = self
            .walls
            .iter()
            .filter_map(|w| w.ray_hit(self.pose.position, dir))
            .fold(f32::INFINITY, f32::min);
        let max = self.params.max_range.as_meters();
        // Rounded to whole millimeters; the cast is exact below `max`.
        (nearest <= max).then(|| Distance::from_mm((nearest * 1000.0).round() as u32))
    }

    /// Line sensors: a sensor sees the line when it lies within half the line width.
    pub(crate) fn read_line(&self) -> LineReading {
        let p = self.params;
        let sees = |left: f32| {
            let at = self.pose.to_world(p.line_sensor_forward, left);
            self.line
                .iter()
                .any(|s| s.distance_to(at) <= p.line_width / 2.0)
        };
        LineReading::new(
            sees(p.line_sensor_spacing),
            sees(0.0),
            sees(-p.line_sensor_spacing),
        )
    }

    /// Photoresistor voltages: ambient level plus a term decreasing with the
    /// squared distance to the light source (higher voltage = more light).
    pub(crate) fn read_light(&self) -> LightReading {
        let p = self.params;
        let level = |left: f32| {
            let mv = self.light.map_or(500.0, |source| {
                let d = self.pose.to_world(0.0, left).sub(source).length();
                500.0 + 3000.0 / (1.0 + 4.0 * d * d)
            });
            Voltage::from_millivolts(mv as u32)
        };
        LightReading {
            left: level(p.light_sensor_offset),
            right: level(-p.light_sensor_offset),
        }
    }
}

/// State shared by the world and its adapters.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) clock: Arc<ManualClock>,
    state: Mutex<WorldState>,
}

impl Shared {
    /// Locks the world after bringing it up to the current time.
    pub(crate) fn synced(&self) -> MutexGuard<'_, WorldState> {
        let now = self.clock.now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.sync(now);
        state
    }
}

/// Builder of a simulated world (Builder pattern, `docs/design-patterns.md` § 8):
/// describes a scenario — initial pose, walls, line, light source, battery,
/// trip flag — then produces a [`SimWorld`] whose adapters are all wired to it.
#[derive(Debug, Clone)]
#[must_use]
pub struct SimWorldBuilder {
    pose: Pose,
    walls: Vec<Segment>,
    line: Vec<Segment>,
    light: Option<Point>,
    battery: Voltage,
    params: SimParams,
    trip_flag: Option<Arc<TripFlag>>,
    start: Timestamp,
}

impl Default for SimWorldBuilder {
    fn default() -> Self {
        Self {
            pose: Pose::default(),
            walls: Vec::new(),
            line: Vec::new(),
            light: None,
            battery: Voltage::from_millivolts(7400),
            params: SimParams::default(),
            trip_flag: None,
            start: Timestamp::default(),
        }
    }
}

impl SimWorldBuilder {
    /// Sets the initial pose of the rover.
    pub fn pose(mut self, pose: Pose) -> Self {
        self.pose = pose;
        self
    }

    /// Adds a wall from `a` to `b`.
    pub fn wall(mut self, a: Point, b: Point) -> Self {
        self.walls.push(Segment { a, b });
        self
    }

    /// Adds a line on the floor, as a polyline through `points`.
    pub fn line(mut self, points: &[Point]) -> Self {
        self.line
            .extend(points.windows(2).map(|w| Segment { a: w[0], b: w[1] }));
        self
    }

    /// Places a light source.
    pub fn light_source(mut self, at: Point) -> Self {
        self.light = Some(at);
        self
    }

    /// Sets the initial battery voltage (default 7.4 V).
    pub fn battery(mut self, voltage: Voltage) -> Self {
        self.battery = voltage;
        self
    }

    /// Overrides the physical parameters.
    pub fn params(mut self, params: SimParams) -> Self {
        self.params = params;
        self
    }

    /// Shares `flag` with the simulated PWM adapters, like the hardware
    /// builder does with the PCA9685 adapters (ADR 0011). A fresh flag is
    /// created otherwise.
    pub fn trip_flag(mut self, flag: Arc<TripFlag>) -> Self {
        self.trip_flag = Some(flag);
        self
    }

    /// Sets the initial clock time (default: origin).
    pub fn start_at(mut self, start: Timestamp) -> Self {
        self.start = start;
        self
    }

    /// Builds the world and all its adapters.
    #[must_use]
    pub fn build(self) -> SimWorld {
        let clock = Arc::new(ManualClock::starting_at(self.start));
        let shared = Arc::new(Shared {
            clock: Arc::clone(&clock),
            state: Mutex::new(WorldState {
                pose: self.pose,
                board: BoardSnapshot::default(),
                battery: self.battery,
                collisions: 0,
                last_update: self.start,
                walls: self.walls,
                line: self.line,
                light: self.light,
                params: self.params,
            }),
        });
        let trip_flag = self.trip_flag.unwrap_or_default();
        SimWorld {
            drivetrain: SimDrivetrain::new(Arc::clone(&shared), Arc::clone(&trip_flag)),
            pan: SimServo::pan(Arc::clone(&shared), Arc::clone(&trip_flag)),
            tilt: SimServo::tilt(Arc::clone(&shared), Arc::clone(&trip_flag)),
            emergency: SimEmergencyStop::new(Arc::clone(&shared)),
            distance: SimDistanceSensor::new(Arc::clone(&shared)),
            line: SimLineSensor::new(Arc::clone(&shared)),
            light: SimLightSensor::new(Arc::clone(&shared)),
            battery: SimBatteryMonitor::new(Arc::clone(&shared)),
            buzzer: SimBuzzer::new(),
            leds: SimLedStrip::new(8),
            camera: Arc::new(SimCamera::new(Arc::clone(&clock))),
            trip_flag,
            clock,
            shared,
        }
    }
}

/// Simulated world with every simulated adapter wired to it.
///
/// Adapters are cheap handles sharing their state: [`SimWorld::rover_ports`]
/// hands clones to the rover while the test keeps the originals to inspect
/// orders and inject faults.
#[derive(Debug)]
pub struct SimWorld {
    shared: Arc<Shared>,
    clock: Arc<ManualClock>,
    trip_flag: Arc<TripFlag>,
    drivetrain: SimDrivetrain,
    pan: SimServo,
    tilt: SimServo,
    emergency: SimEmergencyStop,
    distance: SimDistanceSensor,
    line: SimLineSensor,
    light: SimLightSensor,
    battery: SimBatteryMonitor,
    buzzer: SimBuzzer,
    leds: SimLedStrip,
    camera: Arc<SimCamera>,
}

impl SimWorld {
    /// Starts describing a world.
    pub fn builder() -> SimWorldBuilder {
        SimWorldBuilder::default()
    }

    /// Ports to inject into [`Rover::new`](terrarover_core::rover::Rover::new).
    #[must_use]
    pub fn rover_ports(&self) -> RoverPorts {
        RoverPorts {
            drivetrain: Box::new(self.drivetrain.clone()),
            pan: Box::new(self.pan.clone()),
            tilt: Box::new(self.tilt.clone()),
            distance: Box::new(self.distance.clone()),
            line: Box::new(self.line.clone()),
            light: Box::new(self.light.clone()),
            battery: Box::new(self.battery.clone()),
            emergency: Arc::new(self.emergency.clone()),
            clock: Arc::clone(&self.clock) as Arc<dyn Clock>,
        }
    }

    /// Ports to inject into [`IndicatorObserver::new`](terrarover_core::event::IndicatorObserver::new).
    #[must_use]
    pub fn indicator_ports(&self) -> IndicatorPorts {
        IndicatorPorts {
            buzzer: Some(Box::new(self.buzzer.clone())),
            leds: Some(Box::new(self.leds.clone())),
        }
    }

    /// The world clock.
    #[must_use]
    pub fn clock(&self) -> Arc<ManualClock> {
        Arc::clone(&self.clock)
    }

    /// Advances the world clock by `delta`.
    pub fn advance(&self, delta: Duration) {
        self.clock.advance(delta);
    }

    /// The trip flag shared with the simulated PWM adapters.
    #[must_use]
    pub fn trip_flag(&self) -> Arc<TripFlag> {
        Arc::clone(&self.trip_flag)
    }

    /// Drive train handle (orders received, faults).
    #[must_use]
    pub fn drivetrain(&self) -> &SimDrivetrain {
        &self.drivetrain
    }

    /// Pan servo handle.
    #[must_use]
    pub fn pan(&self) -> &SimServo {
        &self.pan
    }

    /// Tilt servo handle.
    #[must_use]
    pub fn tilt(&self) -> &SimServo {
        &self.tilt
    }

    /// Emergency cut-off handle.
    #[must_use]
    pub fn emergency_stop(&self) -> &SimEmergencyStop {
        &self.emergency
    }

    /// Range finder handle.
    #[must_use]
    pub fn distance_sensor(&self) -> &SimDistanceSensor {
        &self.distance
    }

    /// Line sensor handle.
    #[must_use]
    pub fn line_sensor(&self) -> &SimLineSensor {
        &self.line
    }

    /// Light sensor handle.
    #[must_use]
    pub fn light_sensor(&self) -> &SimLightSensor {
        &self.light
    }

    /// Battery probe handle.
    #[must_use]
    pub fn battery_monitor(&self) -> &SimBatteryMonitor {
        &self.battery
    }

    /// Buzzer handle.
    #[must_use]
    pub fn buzzer(&self) -> &SimBuzzer {
        &self.buzzer
    }

    /// LED strip handle.
    #[must_use]
    pub fn leds(&self) -> &SimLedStrip {
        &self.leds
    }

    /// Simulated camera, shareable like the real one.
    #[must_use]
    pub fn camera(&self) -> Arc<SimCamera> {
        Arc::clone(&self.camera)
    }

    /// Current pose of the rover (after integrating up to now).
    #[must_use]
    pub fn pose(&self) -> Pose {
        self.shared.synced().pose
    }

    /// Outputs physically present on the simulated PWM board.
    #[must_use]
    pub fn board(&self) -> BoardSnapshot {
        self.shared.synced().board
    }

    /// Number of integration steps blocked by a wall so far.
    #[must_use]
    pub fn collisions(&self) -> u32 {
        self.shared.synced().collisions
    }

    /// Changes the battery voltage returned from now on.
    pub fn set_battery(&self, voltage: Voltage) {
        self.shared.synced().battery = voltage;
    }

    /// Ground speed of the rover body for `speed` on both sides, in m/s
    /// (helper for scenario assertions).
    #[must_use]
    pub fn ground_speed(&self, speed: Speed) -> f32 {
        speed.ratio() * self.shared.synced().params.max_ground_speed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_2;
    use terrarover_core::ports::{
        DistanceSensor, Drivetrain, LightSensor, LineSensor, WheelSpeeds,
    };

    fn s(r: f32) -> Speed {
        Speed::from_ratio_saturating(r)
    }

    #[test]
    fn drives_straight_and_turns() {
        let world = SimWorld::builder().build();
        let mut drive = world.drivetrain().clone();
        drive
            .set_wheels(WheelSpeeds::sides(s(1.0), s(1.0)))
            .unwrap();
        world.advance(Duration::from_secs(1));
        assert!((world.pose().position.x - 0.5).abs() < 1e-3);
        drive
            .set_wheels(WheelSpeeds::sides(s(-0.5), s(0.5)))
            .unwrap();
        // omega = 1.0 × 0.5 / 0.15 rad/s → π/2 after 0.15·π/2/0.5 s.
        world.advance(Duration::from_secs_f32(0.15 * FRAC_PI_2 / 0.5));
        assert!((world.pose().heading - FRAC_PI_2).abs() < 1e-2);
        drive.brake().unwrap();
        let before = world.pose();
        world.advance(Duration::from_secs(1));
        assert_eq!(world.pose(), before);
    }

    #[test]
    fn walls_block_motion_and_reflect_ultrasound() {
        let world = SimWorld::builder()
            .wall(Point::new(0.5, -1.0), Point::new(0.5, 1.0))
            .build();
        let mut sensor = world.distance_sensor().clone();
        assert_eq!(sensor.measure().unwrap(), Some(Distance::from_mm(500)));
        let mut drive = world.drivetrain().clone();
        drive
            .set_wheels(WheelSpeeds::sides(s(1.0), s(1.0)))
            .unwrap();
        world.advance(Duration::from_secs(3));
        assert!(world.pose().position.x < 0.41);
        assert!(world.collisions() > 0);
        assert_eq!(sensor.max_range(), Distance::from_cm(300));
    }

    #[test]
    fn no_echo_beyond_max_range() {
        let world = SimWorld::builder()
            .wall(Point::new(5.0, -1.0), Point::new(5.0, 1.0))
            .build();
        assert_eq!(world.distance_sensor().clone().measure().unwrap(), None);
    }

    #[test]
    fn line_and_light_sensors() {
        let world = SimWorld::builder()
            .line(&[Point::new(-1.0, 0.0), Point::new(2.0, 0.0)])
            .light_source(Point::new(0.0, 1.0))
            .build();
        assert_eq!(
            world.line_sensor().clone().read().unwrap(),
            LineReading::new(false, true, false)
        );
        let light = world.light_sensor().clone().read().unwrap();
        assert!(light.left > light.right, "light is on the left");
    }

    #[test]
    fn segment_geometry() {
        let seg = Segment {
            a: Point::new(0.0, 0.0),
            b: Point::new(1.0, 0.0),
        };
        assert!((seg.distance_to(Point::new(0.5, 0.3)) - 0.3).abs() < 1e-6);
        assert!((seg.distance_to(Point::new(2.0, 0.0)) - 1.0).abs() < 1e-6);
        assert!(
            seg.ray_hit(Point::new(0.5, -1.0), Point::new(0.0, 1.0))
                .is_some()
        );
        assert!(
            seg.ray_hit(Point::new(0.5, -1.0), Point::new(1.0, 0.0))
                .is_none()
        );
    }
}
