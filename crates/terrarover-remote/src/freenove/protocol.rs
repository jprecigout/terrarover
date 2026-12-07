//! Freenove text protocol: pure parsing and encoding, no I/O.
//!
//! Anti-corruption layer (Adapter pattern, `docs/design-patterns.md` § 2):
//! the `CMD_*` vocabulary of the Freenove client never leaves this module.
//! Inbound lines become [`Command`]s, outbound [`RoverEvent`]s become lines,
//! and every unit conversion happens here, at the boundary:
//!
//! | Freenove value | Domain value |
//! |---|---|
//! | motor duty `-4095..=4095` | [`Speed`] = duty / 4095 |
//! | mecanum order `angle#speed#angle#speed` | Freenove mecanum mix, then per-side mean |
//! | servo angle `0..=180` (90 = mounting center) | [`Angle`] = angle − 90 degrees |
//! | mode `0..=3` or `one`/`two`/`three`/`four` | [`Command::Stop`] or [`ModeKind`] |
//! | buzzer `0`/`1` | [`Command::SetBuzzer`] |
//! | LED mask + R, G, B `0..=255` | [`Command::SetLeds`] |
//! | battery [`Voltage`] | volts with two decimals (`CMD_POWER#7.40`) |
//! | [`Distance`] | centimeters with two decimals (`CMD_SONIC#25.00`) |
//!
//! Wire format (verified in the Freenove sources `Server/message.py`,
//! `Server/main.py`, `Client/Main.py`): UTF-8 lines ended by `\n`, fields
//! separated by `#`, the first field being the command name. Like the
//! reference parser, surrounding whitespace (hence a trailing `\r`) is
//! stripped and empty fields are skipped; unlike it, a field that is not a
//! number is an error instead of silently becoming `0`.
//!
//! Values outside their documented range are **rejected**, never clamped: a
//! malformed drive order must not move the rover. The complete list of
//! commands and the deviations from the reference server are in
//! `docs/protocole-freenove.md`.

use terrarover_core::command::{Command, DriveCommand, HeadPose, ModeKind};
use terrarover_core::event::{RoverEvent, Telemetry};
use terrarover_core::ports::WheelSpeeds;
use terrarover_core::units::{Angle, Distance, Rgb, Speed, Voltage};

/// Separator between the fields of a line.
pub const FIELD_SEPARATOR: char = '#';

/// Largest motor duty accepted (12-bit PCA9685 resolution used by Freenove).
pub const MAX_DUTY: i64 = 4095;

/// Freenove servo angle of the mounting center (`docs/materiel.md` § 4.3).
pub const SERVO_CENTER_DEGREES: i64 = 90;

/// Largest Freenove servo angle.
pub const MAX_SERVO_DEGREES: i64 = 180;

/// Longest field value copied into an error message, in characters: a
/// hostile client must not be able to flood the log with huge values.
const MAX_ECHOED_CHARS: usize = 32;

/// Names of the commands, as sent on the wire.
pub mod names {
    /// Per-wheel duties: `CMD_MOTOR#fl#rl#fr#rr`.
    pub const MOTOR: &str = "CMD_MOTOR";
    /// Mecanum order `CMD_M_MOTOR#angle1#speed1#angle2#speed2`, converted
    /// to classic skid-steer driving.
    pub const MECANUM_MOTOR: &str = "CMD_M_MOTOR";
    /// Mecanum rotation mode, same fields as [`MECANUM_MOTOR`]: a stop while
    /// `speed2 != 0` (continuous rotation), a mecanum order otherwise.
    pub const CAR_ROTATE: &str = "CMD_CAR_ROTATE";
    /// LED colour: `CMD_LED#mask#r#g#b`.
    pub const LED: &str = "CMD_LED";
    /// LED animation mode: `CMD_LED_MOD#n`.
    pub const LED_MODE: &str = "CMD_LED_MOD";
    /// Servo angle: `CMD_SERVO#servo#angle`.
    pub const SERVO: &str = "CMD_SERVO";
    /// Buzzer: `CMD_BUZZER#0|1`.
    pub const BUZZER: &str = "CMD_BUZZER";
    /// Ultrasonic distance request / report.
    pub const SONIC: &str = "CMD_SONIC";
    /// Photoresistor request / report.
    pub const LIGHT: &str = "CMD_LIGHT";
    /// Line sensor request / report.
    pub const LINE: &str = "CMD_LINE";
    /// Battery voltage request / report.
    pub const POWER: &str = "CMD_POWER";
    /// Driving mode: `CMD_MODE#n`.
    pub const MODE: &str = "CMD_MODE";
}

/// Why a line was refused. The command server logs it and ignores the line.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProtocolError {
    /// The command name is not part of the protocol.
    #[error("unknown command {0:?}")]
    UnknownCommand(String),
    /// A known command is not supported by TerraRover.
    #[error("{command} is not supported: {reason}")]
    Unsupported {
        /// Command name.
        command: &'static str,
        /// Short explanation.
        reason: &'static str,
    },
    /// A mandatory field is absent.
    #[error("{command}: missing field `{field}`")]
    MissingField {
        /// Command name.
        command: &'static str,
        /// Name of the missing field.
        field: &'static str,
    },
    /// A field is not a finite number (or a known keyword).
    #[error("{command}: field `{field}` is not a number: {value:?}")]
    InvalidNumber {
        /// Command name.
        command: &'static str,
        /// Field name.
        field: &'static str,
        /// Received text (truncated).
        value: String,
    },
    /// A field lies outside its accepted range.
    #[error("{command}: field `{field}` = {value} is outside {min}..={max}")]
    OutOfRange {
        /// Command name.
        command: &'static str,
        /// Field name.
        field: &'static str,
        /// Received value (rounded).
        value: i64,
        /// Inclusive lower bound.
        min: i64,
        /// Inclusive upper bound.
        max: i64,
    },
    /// A line exceeded the buffer limit and was discarded up to its end.
    #[error("line longer than {max} bytes discarded")]
    LineTooLong {
        /// Limit in bytes.
        max: usize,
    },
    /// A line is not valid UTF-8.
    #[error("line is not valid UTF-8")]
    InvalidUtf8,
}

/// Servo addressed by `CMD_SERVO`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeadAxis {
    /// Servo 0, horizontal.
    Pan,
    /// Servo 1, vertical.
    Tilt,
}

/// Telemetry the client asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TelemetryRequest {
    /// One battery report (`CMD_POWER`), sent with the next telemetry.
    Power,
    /// Start (`true`) or stop periodic distance reports (`CMD_SONIC#1|0`).
    Sonic(bool),
    /// Start or stop periodic photoresistor reports (`CMD_LIGHT#1|0`).
    Light(bool),
    /// Start or stop periodic line-sensor reports (`CMD_LINE#1|0`).
    Line(bool),
}

/// Meaning of one valid line.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// A complete rover command.
    Command(Command),
    /// One servo moved; the other axis is kept by the [`Session`].
    Servo {
        /// Servo concerned.
        axis: HeadAxis,
        /// Target angle relative to the mounting center.
        angle: Angle,
    },
    /// A telemetry request, handled by the [`Session`].
    Telemetry(TelemetryRequest),
}

/// Parses one line (without its `\n`) into a [`Message`].
///
/// Returns `Ok(None)` for a blank line and for valid lines that require no
/// action (`CMD_LED` with an empty mask, `CMD_LED_MOD#1`).
///
/// # Errors
/// A [`ProtocolError`] describing the first problem found.
pub fn parse_message(line: &str) -> Result<Option<Message>, ProtocolError> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let mut fields = line.split(FIELD_SEPARATOR);
    // `split` always yields at least one item.
    let name = fields.next().unwrap_or_default().trim();
    // Like `Message_Parse.parse`: empty fields (e.g. a trailing `#`) are skipped.
    let params: Vec<&str> = fields.map(str::trim).filter(|f| !f.is_empty()).collect();
    let args = Args {
        command: "",
        params: &params,
    };
    match name {
        names::MOTOR => parse_motor(args.named(names::MOTOR)),
        names::MECANUM_MOTOR => parse_mecanum_motor(args.named(names::MECANUM_MOTOR)),
        names::CAR_ROTATE => parse_car_rotate(args.named(names::CAR_ROTATE)),
        names::SERVO => parse_servo(args.named(names::SERVO)),
        names::MODE => parse_mode(args.named(names::MODE)),
        names::BUZZER => {
            let args = args.named(names::BUZZER);
            let on = args.ranged(0, "state", 0, 1)? == 1;
            Ok(Some(Message::Command(Command::SetBuzzer(on))))
        }
        names::LED => parse_led(args.named(names::LED)),
        names::LED_MODE => parse_led_mode(args.named(names::LED_MODE)),
        names::POWER => Ok(Some(Message::Telemetry(TelemetryRequest::Power))),
        names::SONIC => {
            let on = args.named(names::SONIC).switch()?;
            Ok(Some(Message::Telemetry(TelemetryRequest::Sonic(on))))
        }
        names::LIGHT => {
            let on = args.named(names::LIGHT).switch()?;
            Ok(Some(Message::Telemetry(TelemetryRequest::Light(on))))
        }
        names::LINE => {
            let on = args.named(names::LINE).switch()?;
            Ok(Some(Message::Telemetry(TelemetryRequest::Line(on))))
        }
        other => Err(ProtocolError::UnknownCommand(truncate(other))),
    }
}

/// Encodes an event for the client, without session state (every report enabled).
///
/// Returns `None` when the event has no Freenove equivalent. The result may
/// hold several lines, each ended by `\n`.
#[must_use]
pub fn encode_event(event: &RoverEvent) -> Option<String> {
    let mut session = Session::new();
    session.reports = Reports {
        power: true,
        sonic: true,
        light: true,
        line: true,
    };
    session.encode_event(event)
}

/// Which reports the client asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Reports {
    /// One battery report is pending.
    power: bool,
    sonic: bool,
    light: bool,
    line: bool,
}

/// Protocol state of one client connection.
///
/// The Freenove client moves one servo per message and asks for telemetry
/// explicitly; the session remembers the last head pose it commanded and the
/// reports it subscribed to, so that the core only sees complete
/// [`Command`]s and the client only receives what it asked for.
#[derive(Debug, Clone, Default)]
pub struct Session {
    head: HeadPose,
    reports: Reports,
}

impl Session {
    /// New connection: head at the center, no report requested.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Head pose last requested by this client.
    #[must_use]
    pub fn head(&self) -> HeadPose {
        self.head
    }

    /// Parses `line` (with or without its `\n`) and updates the session.
    ///
    /// Returns the command to forward to the rover, if any: telemetry
    /// requests give `Ok(None)`, and a `CMD_SERVO` line gives a
    /// [`Command::PointHead`] in which the **other** axis stays where this
    /// client last put it. There is deliberately no stateless variant: it
    /// would recenter the other axis at every servo message.
    ///
    /// # Errors
    /// A [`ProtocolError`]; the session is left unchanged.
    ///
    /// # Example
    /// ```
    /// use terrarover_core::command::{Command, DriveCommand};
    /// use terrarover_remote::freenove::Session;
    ///
    /// let mut session = Session::new();
    /// let command = session.handle_line("CMD_MOTOR#4095#4095#-4095#-4095\n")?;
    /// assert!(matches!(command, Some(Command::Drive(DriveCommand::Wheels(_)))));
    /// session.handle_line("CMD_SERVO#0#120")?; // pan +30°
    /// let Some(Command::PointHead(pose)) = session.handle_line("CMD_SERVO#1#60")? else {
    ///     unreachable!("a servo line always points the head");
    /// };
    /// assert_eq!(pose.pan.degrees(), 30.0); // pan kept while tilting
    /// assert!(session.handle_line("CMD_UNKNOWN#1").is_err());
    /// # Ok::<(), terrarover_remote::freenove::ProtocolError>(())
    /// ```
    pub fn handle_line(&mut self, line: &str) -> Result<Option<Command>, ProtocolError> {
        Ok(match parse_message(line)? {
            None => None,
            Some(Message::Command(command)) => Some(command),
            Some(Message::Servo { axis, angle }) => {
                match axis {
                    HeadAxis::Pan => self.head.pan = angle,
                    HeadAxis::Tilt => self.head.tilt = angle,
                }
                Some(Command::PointHead(self.head))
            }
            Some(Message::Telemetry(request)) => {
                match request {
                    TelemetryRequest::Power => self.reports.power = true,
                    TelemetryRequest::Sonic(on) => self.reports.sonic = on,
                    TelemetryRequest::Light(on) => self.reports.light = on,
                    TelemetryRequest::Line(on) => self.reports.line = on,
                }
                None
            }
        })
    }

    /// Encodes `event` into the lines this client asked for.
    ///
    /// Telemetry carries the battery voltage (once per `CMD_POWER` request)
    /// and the subscribed sensor reports; a low-battery alert is always sent
    /// as `CMD_POWER`. Returns `None` when there is nothing to send.
    pub fn encode_event(&mut self, event: &RoverEvent) -> Option<String> {
        let mut out = String::new();
        match event {
            RoverEvent::Telemetry(telemetry) => self.encode_telemetry(telemetry, &mut out),
            RoverEvent::BatteryLow(voltage) => push_power(&mut out, *voltage),
            _ => {}
        }
        (!out.is_empty()).then_some(out)
    }

    fn encode_telemetry(&mut self, telemetry: &Telemetry, out: &mut String) {
        if self.reports.power {
            if let Some(voltage) = telemetry.battery {
                push_power(out, voltage);
                // One answer per request, as the reference server does.
                self.reports.power = false;
            }
        }
        // `Some(None)` (no echo within range) is not reported: the client
        // would display it as an obstacle at the reported distance.
        if let (true, Some(Some(distance))) = (self.reports.sonic, telemetry.distance) {
            push_line(out, names::SONIC, &[format_centimeters(distance)]);
        }
        if let (true, Some(light)) = (self.reports.light, telemetry.light) {
            push_line(
                out,
                names::LIGHT,
                &[format_volts(light.left), format_volts(light.right)],
            );
        }
        if let (true, Some(line)) = (self.reports.line, telemetry.line) {
            let bit = |b: bool| if b { "1" } else { "0" }.to_owned();
            push_line(
                out,
                names::LINE,
                &[bit(line.left), bit(line.center), bit(line.right)],
            );
        }
    }
}

/// Splits a byte stream into lines, with a bounded buffer.
///
/// TCP gives no message boundaries: one read may hold several lines, or end
/// in the middle of one. Bytes are accumulated up to `max_line_bytes`; a line
/// growing beyond that (a client that never sends `\n`) is reported once as
/// [`ProtocolError::LineTooLong`] and discarded up to its end, so memory use
/// stays bounded whatever the client sends.
#[derive(Debug, Clone)]
pub struct LineBuffer {
    pending: Vec<u8>,
    max_line_bytes: usize,
    discarding: bool,
}

impl LineBuffer {
    /// Creates a buffer accepting lines of at most `max_line_bytes` bytes
    /// (excluding the `\n` and an optional `\r` before it).
    #[must_use]
    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            pending: Vec::with_capacity(max_line_bytes.min(4096)),
            max_line_bytes,
            discarding: false,
        }
    }

    /// Bytes of the incomplete line kept so far.
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Feeds received bytes; calls `on_line` for every complete line (without
    /// `\n` nor trailing `\r`) or error, in order.
    pub fn push(&mut self, bytes: &[u8], mut on_line: impl FnMut(Result<&str, ProtocolError>)) {
        let mut rest = bytes;
        while !rest.is_empty() {
            let newline = rest.iter().position(|&b| b == b'\n');
            let (chunk, complete) = match newline {
                Some(at) => (&rest[..at], true),
                None => (rest, false),
            };
            rest = newline.map_or(&[][..], |at| &rest[at + 1..]);

            if self.discarding {
                // Still inside an oversized line: drop it up to its end.
                self.discarding = !complete;
                continue;
            }
            // A trailing `\r` (CRLF client) is not part of the line: the same
            // text must fit whatever the line ending. When the `\r` ends an
            // incomplete chunk it is not counted yet either; if more bytes
            // follow it, it is no longer last and counts again.
            let total = self.pending.len() + chunk.len();
            let last = chunk.last().or_else(|| self.pending.last());
            let content = if last == Some(&b'\r') {
                total - 1
            } else {
                total
            };
            if content > self.max_line_bytes {
                self.pending.clear();
                self.discarding = !complete;
                on_line(Err(ProtocolError::LineTooLong {
                    max: self.max_line_bytes,
                }));
                continue;
            }
            self.pending.extend_from_slice(chunk);
            if complete {
                let mut line = self.pending.as_slice();
                if let Some(stripped) = line.strip_suffix(b"\r") {
                    line = stripped;
                }
                match std::str::from_utf8(line) {
                    Ok(text) => on_line(Ok(text)),
                    Err(_) => on_line(Err(ProtocolError::InvalidUtf8)),
                }
                self.pending.clear();
            }
        }
    }
}

/// Parameters of one command, with typed accessors.
#[derive(Debug, Clone, Copy)]
struct Args<'a> {
    command: &'static str,
    params: &'a [&'a str],
}

impl<'a> Args<'a> {
    fn named(self, command: &'static str) -> Self {
        Self { command, ..self }
    }

    fn raw(&self, index: usize, field: &'static str) -> Result<&'a str, ProtocolError> {
        self.params
            .get(index)
            .copied()
            .ok_or(ProtocolError::MissingField {
                command: self.command,
                field,
            })
    }

    /// Integer value of a field. Like the reference parser
    /// (`round(float(x))`), a decimal value is accepted and rounded (half
    /// away from zero here, a difference that only matters for exact `.5`).
    fn number(&self, index: usize, field: &'static str) -> Result<i64, ProtocolError> {
        let raw = self.raw(index, field)?;
        if let Ok(value) = raw.parse::<i64>() {
            return Ok(value);
        }
        let invalid = || ProtocolError::InvalidNumber {
            command: self.command,
            field,
            value: truncate(raw),
        };
        let value = raw.parse::<f64>().map_err(|_| invalid())?;
        // The bound keeps the conversion exact and far from `i64` limits;
        // every accepted range is much smaller anyway.
        if !value.is_finite() || value.abs() > 1e12 {
            return Err(invalid());
        }
        #[allow(clippy::cast_possible_truncation)] // bounded just above
        Ok(value.round() as i64)
    }

    fn ranged(
        &self,
        index: usize,
        field: &'static str,
        min: i64,
        max: i64,
    ) -> Result<i64, ProtocolError> {
        let value = self.number(index, field)?;
        if (min..=max).contains(&value) {
            Ok(value)
        } else {
            Err(ProtocolError::OutOfRange {
                command: self.command,
                field,
                value,
                min,
                max,
            })
        }
    }

    /// Optional `1`/`0` switch of the report requests; absent means "on".
    fn switch(&self) -> Result<bool, ProtocolError> {
        if self.params.is_empty() {
            Ok(true)
        } else {
            Ok(self.ranged(0, "state", 0, 1)? == 1)
        }
    }
}

fn parse_motor(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    const FIELDS: [&str; 4] = ["front_left", "rear_left", "front_right", "rear_right"];
    let mut duties = [0_i64; 4];
    for (index, (duty, field)) in duties.iter_mut().zip(FIELDS).enumerate() {
        *duty = args.ranged(index, field, -MAX_DUTY, MAX_DUTY)?;
    }
    // The client sends `CMD_MOTOR#0#0#0#0` when a key is released: it means
    // "stop", which also leaves an autonomous mode as in the reference
    // server (`car_mode = 1`). `Stop` returns to `Idle` and brakes at once
    // instead of waiting for the command timeout.
    if duties.iter().all(|&d| d == 0) {
        return Ok(Some(Message::Command(Command::Stop)));
    }
    // Field order (Freenove `set_motor_model`): left upper, left lower,
    // right upper, right lower = front-left, rear-left, front-right, rear-right.
    let speeds = duties.map(duty_to_speed);
    Ok(Some(Message::Command(Command::Drive(
        DriveCommand::Wheels(WheelSpeeds::from_array(speeds)),
    ))))
}

/// `duty` must already be within `±MAX_DUTY`.
fn duty_to_speed(duty: i64) -> Speed {
    // Exact in `f32`: |duty| ≤ 4095 < 2^24.
    #[allow(clippy::cast_precision_loss)]
    Speed::from_ratio_saturating(duty as f32 / MAX_DUTY as f32)
}

/// Largest angle of a mecanum order, in degrees. The client sends
/// −135..=180; the reference server accepts any angle (its trigonometry is
/// periodic), so ±180° covers every direction without ambiguity.
pub const MAX_MECANUM_DEGREES: i64 = 180;

/// One mecanum order as sent by the client: two "sticks", each a direction
/// and a magnitude.
///
/// Field meaning, verified in the Freenove sources (`Server/main.py`,
/// `CMD_M_MOTOR` branch, and `Client/Main.py`): the left stick (`angle1`,
/// `speed1`) is a translation, `angle1` in degrees measured from straight
/// ahead, positive to the left (0 = forward, 90 = left, 180 = backward); the
/// right stick only contributes its sideways component, a rotation
/// (`angle2 = 90` = counter-clockwise, `-90` = clockwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MecanumOrder {
    left_angle: i64,
    left_speed: i64,
    right_angle: i64,
    right_speed: i64,
}

impl MecanumOrder {
    /// Reads and range-checks the four fields; speeds are magnitudes in
    /// Freenove duty units (`0..=4095`), the direction coming from the angle.
    fn parse(args: &Args<'_>) -> Result<Self, ProtocolError> {
        let angle =
            |index, field| args.ranged(index, field, -MAX_MECANUM_DEGREES, MAX_MECANUM_DEGREES);
        let speed = |index, field| args.ranged(index, field, 0, MAX_DUTY);
        Ok(Self {
            left_angle: angle(0, "left_angle")?,
            left_speed: speed(1, "left_speed")?,
            right_angle: angle(2, "right_angle")?,
            right_speed: speed(3, "right_speed")?,
        })
    }

    /// Converts the order to classic (non-mecanum) four-wheel driving.
    ///
    /// The kit has ordinary wheels, which cannot slide sideways. Rather than
    /// inventing a new mapping, the wheel duties are first computed exactly
    /// as the Freenove server would for mecanum wheels (so every key keeps
    /// the meaning the client gives it), then each side is driven at the
    /// mean of its front and rear duties. On a skid-steer chassis both wheels
    /// of a side are mechanically coupled through the ground, so the mean is
    /// the only part of the mecanum command that such a side can realise:
    ///
    /// - forward, backward and in-place turns set equal duties on each side:
    ///   reproduced exactly;
    /// - a pure lateral translation sets opposite duties on the two wheels
    ///   of a side: the mean is 0, so the rover stops instead of fighting
    ///   its own wheels;
    /// - a diagonal drives one wheel per side: the mean is a reduced forward
    ///   or backward drive (1500 at 45° gives 1060 per side, i.e. ≈ 26 %).
    ///
    /// When both sides end at 0 the result is [`Command::Stop`], like an
    /// all-zero `CMD_MOTOR`.
    fn to_classic_command(self) -> Command {
        let [front_left, rear_left, front_right, rear_right] = freenove_mecanum_duties(
            self.left_angle,
            self.left_speed,
            self.right_angle,
            self.right_speed,
        )
        // `Ordinary_Car.duty_range` saturates each wheel to ±4095 before
        // driving it: saturating before averaging keeps the speeds a
        // mecanum car would really reach (a full-power diagonal gives
        // (0, 4095) on a side, hence half power, not 5790 / 2).
        .map(|duty| duty.clamp(-MAX_DUTY, MAX_DUTY));
        if front_left + rear_left == 0 && front_right + rear_right == 0 {
            return Command::Stop;
        }
        Command::Drive(DriveCommand::Wheels(WheelSpeeds::sides(
            mean_duty_to_speed(front_left, rear_left),
            mean_duty_to_speed(front_right, rear_right),
        )))
    }
}

/// Wheel duties of the Freenove mecanum mix, before saturation, in the
/// order front-left, rear-left, front-right, rear-right (`set_motor_model`).
///
/// Mirrors the `CMD_M_MOTOR` branch of `Server/main.py` expression by
/// expression, including Python's `int()` that truncates toward zero
/// (`as i64` does the same), so that the duties are bit-identical to those
/// of the reference server. `LX`/`LY` are the sideways (positive = right) and
/// forward components of the left stick, `RX` the rotation of the right stick
/// (its forward component `RY` is computed but unused by Freenove).
fn freenove_mecanum_duties(
    left_angle: i64,
    left_speed: i64,
    right_angle: i64,
    right_speed: i64,
) -> [i64; 4] {
    // `i64 -> f64` is exact: every input is bounded by the parser
    // (|x| <= 4095). `f64 -> i64` deliberately truncates toward zero like
    // Python's `int()`; |result| <= 4095, far from the `i64` limits.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let component = |speed: i64, angle: i64, trig: fn(f64) -> f64| -> i64 {
        (speed as f64 * trig((angle as f64).to_radians())) as i64
    };
    let lx = -component(left_speed, left_angle, f64::sin);
    let ly = component(left_speed, left_angle, f64::cos);
    let rx = component(right_speed, right_angle, f64::sin);
    let front_right = ly - lx + rx;
    let front_left = ly + lx - rx;
    let rear_left = ly - lx - rx;
    let rear_right = ly + lx + rx;
    [front_left, rear_left, front_right, rear_right]
}

/// Speed of the mean of two duties already within `±MAX_DUTY`.
fn mean_duty_to_speed(front: i64, rear: i64) -> Speed {
    // Exact in `f32`: |front + rear| ≤ 8190 < 2^24; dividing by twice the
    // full scale avoids an integer division that would drop half a unit.
    #[allow(clippy::cast_precision_loss)]
    Speed::from_ratio_saturating((front + rear) as f32 / (2 * MAX_DUTY) as f32)
}

/// `CMD_M_MOTOR`: mecanum order converted to classic driving
/// ([`MecanumOrder::to_classic_command`]).
fn parse_mecanum_motor(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    let order = MecanumOrder::parse(&args)?;
    Ok(Some(Message::Command(order.to_classic_command())))
}

/// `CMD_CAR_ROTATE`: the client's "Rotate-Off" mode.
///
/// In the reference server, `speed2 = 0` stops the rotation thread and
/// applies the same mecanum mix as `CMD_M_MOTOR`: it is converted the same
/// way. Any other value starts `Car.mode_rotate` in a background thread: the
/// car spins at a fixed duty of 2000 while its translation direction is
/// turned by 5° every few milliseconds (scaled by the battery voltage), so
/// that it drifts in a fixed direction while spinning, until the next
/// `speed2 = 0` order. This is **not** reproduced and gives
/// [`Command::Stop`]:
///
/// - the drift needs sideways wheel motion, impossible with classic wheels;
///   what remains per side (`VY ∓ 2000`, `VY` sweeping ±2000) is a pivot
///   whose direction ignores the key pressed: forward, backward and every
///   diagonal key would all make the rover spin counter-clockwise, an
///   unexpected motion;
/// - the motion is generated by the server alone, without operator input,
///   which the command model of the core (one drive order per operator
///   message, bounded by the command timeout) deliberately excludes.
///
/// `speed2` is read first and, when it is not 0, the other fields are not
/// range-checked: the order means "stop" whatever they hold, and rejecting
/// it would leave the previous drive running until the command timeout.
fn parse_car_rotate(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    if args.number(3, "right_speed")? != 0 {
        return Ok(Some(Message::Command(Command::Stop)));
    }
    let order = MecanumOrder::parse(&args)?;
    Ok(Some(Message::Command(order.to_classic_command())))
}

fn parse_servo(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    let axis = match args.ranged(0, "servo", 0, 7)? {
        0 => HeadAxis::Pan,
        1 => HeadAxis::Tilt,
        // Channels 10–15 (servos 2–7) exist on the board but are unused by the kit.
        _ => {
            return Err(ProtocolError::Unsupported {
                command: names::SERVO,
                reason: "only servos 0 (pan) and 1 (tilt) are fitted",
            });
        }
    };
    let degrees = args.ranged(1, "angle", 0, MAX_SERVO_DEGREES)?;
    // Freenove angle 90 is the mounting center for both servos; the pan
    // servo direction inversion belongs to the hardware calibration.
    #[allow(clippy::cast_precision_loss)] // |degrees - 90| ≤ 90
    let angle = Angle::from_degrees((degrees - SERVO_CENTER_DEGREES) as f32).map_err(|_| {
        ProtocolError::OutOfRange {
            command: names::SERVO,
            field: "angle",
            value: degrees,
            min: 0,
            max: MAX_SERVO_DEGREES,
        }
    })?;
    Ok(Some(Message::Servo { axis, angle }))
}

fn parse_mode(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    // The PC client sends words, decoded by the reference parser with this
    // (non-monotonic) table: M-Free, M-Light, M-Sonic, M-Line.
    let number = match args.raw(0, "mode")? {
        "one" => 0,
        "two" => 1,
        "three" => 3,
        "four" => 2,
        _ => args.ranged(0, "mode", 0, 3)?,
    };
    let command = match number {
        // Manual: stop the current mode and the motors (`set_motor_model(0, 0, 0, 0)`).
        0 => Command::Stop,
        1 => Command::SetMode(ModeKind::LightFollowing),
        2 => Command::SetMode(ModeKind::LineFollowing),
        _ => Command::SetMode(ModeKind::ObstacleAvoidance),
    };
    Ok(Some(Message::Command(command)))
}

fn parse_led(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    let mask = args.ranged(0, "mask", 0, 255)?;
    let channel = |index, field| {
        args.ranged(index, field, 0, 255)
            .map(|v| u8::try_from(v).unwrap_or(u8::MAX))
    };
    let color = Rgb::new(
        channel(1, "red")?,
        channel(2, "green")?,
        channel(3, "blue")?,
    );
    // The mask selects LEDs (bit i = LED i); the core only sets every LED to
    // one colour, so any non-empty mask applies the colour to the whole strip.
    Ok((mask != 0).then_some(Message::Command(Command::SetLeds(color))))
}

fn parse_led_mode(args: Args<'_>) -> Result<Option<Message>, ProtocolError> {
    match args.ranged(0, "mode", 0, 5)? {
        0 => Ok(Some(Message::Command(Command::SetLeds(Rgb::OFF)))),
        // Mode 1 enables `CMD_LED`, which TerraRover always honours.
        1 => Ok(None),
        _ => Err(ProtocolError::Unsupported {
            command: names::LED_MODE,
            reason: "LED animations are not implemented",
        }),
    }
}

fn push_line(out: &mut String, name: &str, fields: &[String]) {
    out.push_str(name);
    for field in fields {
        out.push(FIELD_SEPARATOR);
        out.push_str(field);
    }
    out.push('\n');
}

fn push_power(out: &mut String, voltage: Voltage) {
    push_line(out, names::POWER, &[format_volts(voltage)]);
}

/// Volts with two decimals, computed from integer millivolts (no float
/// rounding surprise such as `7.399999`).
fn format_volts(voltage: Voltage) -> String {
    let mv = voltage.as_millivolts();
    let centivolts = (mv + 5) / 10;
    format!("{}.{:02}", centivolts / 100, centivolts % 100)
}

/// Centimeters with two decimals, from integer millimeters.
fn format_centimeters(distance: Distance) -> String {
    let mm = distance.as_mm();
    format!("{}.{}0", mm / 10, mm % 10)
}

fn truncate(text: &str) -> String {
    text.chars().take(MAX_ECHOED_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use terrarover_core::ports::{LightReading, LineReading};
    use terrarover_core::state::RoverState;
    use terrarover_core::units::Timestamp;

    /// One line through a fresh [`Session`] (head centered, no report).
    fn parse_line(line: &str) -> Result<Option<Command>, ProtocolError> {
        Session::new().handle_line(line)
    }

    fn wheels(line: &str) -> [f32; 4] {
        match parse_line(line) {
            Ok(Some(Command::Drive(DriveCommand::Wheels(w)))) => w.to_array().map(Speed::ratio),
            other => panic!("unexpected result for {line:?}: {other:?}"),
        }
    }

    fn error(line: &str) -> ProtocolError {
        parse_line(line).expect_err(line)
    }

    // ----- CMD_MOTOR -----

    #[test]
    fn motor_duties_become_normalized_wheel_speeds_in_freenove_order() {
        assert_eq!(
            wheels("CMD_MOTOR#4095#-4095#2048#0"),
            [1.0, -1.0, 2048.0 / 4095.0, 0.0]
        );
        assert_eq!(
            wheels("CMD_MOTOR#-1500#-1500#1500#1500")[0],
            -1500.0 / 4095.0
        );
    }

    #[test]
    fn all_zero_duties_mean_stop() {
        assert_eq!(parse_line("CMD_MOTOR#0#0#0#0"), Ok(Some(Command::Stop)));
        assert_eq!(
            parse_line("CMD_MOTOR#0.2#0#-0.4#0"),
            Ok(Some(Command::Stop))
        );
    }

    #[test]
    fn motor_limits_are_inclusive_and_out_of_range_is_rejected() {
        assert_eq!(wheels("CMD_MOTOR#-4095#4095#1#-1")[1], 1.0);
        assert_eq!(
            error("CMD_MOTOR#4096#0#0#0"),
            ProtocolError::OutOfRange {
                command: "CMD_MOTOR",
                field: "front_left",
                value: 4096,
                min: -4095,
                max: 4095,
            }
        );
        assert!(matches!(
            error("CMD_MOTOR#0#0#0#-5000"),
            ProtocolError::OutOfRange {
                field: "rear_right",
                ..
            }
        ));
    }

    #[test]
    fn decimal_duties_are_rounded_like_the_reference_parser() {
        assert_eq!(wheels("CMD_MOTOR#1499.6#0#0#0")[0], 1500.0 / 4095.0);
        assert!(matches!(
            error("CMD_MOTOR#4095.6#0#0#0"),
            ProtocolError::OutOfRange { value: 4096, .. }
        ));
    }

    #[test]
    fn missing_motor_fields_are_rejected() {
        assert_eq!(
            error("CMD_MOTOR#1#2#3"),
            ProtocolError::MissingField {
                command: "CMD_MOTOR",
                field: "rear_right",
            }
        );
        assert!(matches!(
            error("CMD_MOTOR"),
            ProtocolError::MissingField { .. }
        ));
        // Empty fields are skipped, so they do not stand for a missing value.
        assert!(matches!(
            error("CMD_MOTOR#1##2#3"),
            ProtocolError::MissingField { .. }
        ));
    }

    #[test]
    fn extra_fields_and_trailing_separator_are_ignored() {
        assert_eq!(wheels("CMD_MOTOR#4095#4095#4095#4095#99#"), [1.0; 4]);
    }

    #[test]
    fn non_numeric_and_non_finite_values_are_rejected() {
        assert!(matches!(
            error("CMD_MOTOR#abc#0#0#0"),
            ProtocolError::InvalidNumber { field: "front_left", ref value, .. } if value == "abc"
        ));
        for bad in ["NaN", "inf", "-inf", "1e300", "0x10"] {
            assert!(
                matches!(
                    error(&format!("CMD_MOTOR#{bad}#0#0#0")),
                    ProtocolError::InvalidNumber { .. }
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn long_invalid_values_are_truncated_in_errors() {
        let long = "x".repeat(1000);
        match error(&format!("CMD_MOTOR#{long}#0#0#0")) {
            ProtocolError::InvalidNumber { value, .. } => assert_eq!(value.len(), 32),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn whitespace_and_crlf_are_stripped() {
        assert_eq!(wheels("  CMD_MOTOR # 4095 #4095#4095#4095 \r\n"), [1.0; 4]);
    }

    // ----- CMD_M_MOTOR / CMD_CAR_ROTATE -----

    /// Same speed on both wheels of each side, from Freenove duties.
    fn sides(left: i64, right: i64) -> [f32; 4] {
        let (l, r) = (duty_to_speed(left).ratio(), duty_to_speed(right).ratio());
        [l, l, r, r]
    }

    /// Lines sent by `Client/Main.py` in its default mode (`Wheel_Flag = 1`,
    /// `Rotate_Flag = 1`), one per key, with the expected classic drive.
    #[test]
    fn mecanum_keys_of_the_pc_client_become_classic_driving() {
        let cases = [
            // W, `on_btn_ForWard`: every Freenove wheel at +1500.
            ("CMD_M_MOTOR#0#1500#0#0", sides(1500, 1500)),
            // S, `on_btn_BackWard`: every wheel at −1500.
            ("CMD_M_MOTOR#180#1500#0#0", sides(-1500, -1500)),
            // Shift+A, `on_btn_Turn_Left`: Freenove (−1500, −1500, 1500, 1500).
            ("CMD_M_MOTOR#0#0#90#1500", sides(-1500, 1500)),
            // Shift+D, `on_btn_Turn_Right`: Freenove (1500, 1500, −1500, −1500).
            ("CMD_M_MOTOR#0#0#-90#1500", sides(1500, -1500)),
            // Q, `on_btn_Dialeft`: Freenove (0, 2120, 2120, 0) → reduced forward.
            ("CMD_M_MOTOR#45#1500#0#0", sides(1060, 1060)),
            // E, `on_btn_Diaright`: Freenove (2120, 0, 0, 2120).
            ("CMD_M_MOTOR#-45#1500#0#0", sides(1060, 1060)),
            // Z, `on_btn_Diad_left`: Freenove (−2120, 0, 0, −2120) → reduced backward.
            ("CMD_M_MOTOR#135#1500#0#0", sides(-1060, -1060)),
            // X, `on_btn_Diad_right`: Freenove (0, −2120, −2120, 0).
            ("CMD_M_MOTOR#-135#1500#0#0", sides(-1060, -1060)),
        ];
        for (line, expected) in cases {
            assert_eq!(wheels(line), expected, "{line}");
        }
    }

    #[test]
    fn mecanum_lateral_translation_and_release_stop_the_rover() {
        for line in [
            // A, `on_btn_Moveleft`: Freenove (−1500, 1500, 1500, −1500), zero per side.
            "CMD_M_MOTOR#90#1500#0#0",
            // D, `on_btn_Moveright`: Freenove (1500, −1500, −1500, 1500).
            "CMD_M_MOTOR#-90#1500#0#0",
            // Key release, `on_btn_Stop` (`M_Stop`).
            "CMD_M_MOTOR#0#0#0#0",
        ] {
            assert_eq!(parse_line(line), Ok(Some(Command::Stop)), "{line}");
        }
    }

    #[test]
    fn mecanum_wheel_duties_are_saturated_like_freenove_before_averaging() {
        // Freenove (0, 5790, 5790, 0) saturated to (0, 4095, 4095, 0) by
        // `duty_range`: half power on each side, not 5790 / 2 = 2895.
        assert_eq!(wheels("CMD_M_MOTOR#45#4095#0#0"), [0.5; 4]);
        // Both sticks: Freenove (0, 0, 8190, 8190) → pivot on the left side.
        assert_eq!(wheels("CMD_M_MOTOR#0#4095#90#4095"), sides(0, 4095));
        // Values computed with the expressions of `Server/main.py` in
        // Python: `int()` truncates toward zero, so 1000 × sin 30° =
        // 499.99999999999994 gives LX = −499 (LY = 866, RX = −606).
        assert_eq!(
            freenove_mecanum_duties(30, 1000, -60, 700),
            [973, 1971, 759, -239]
        );
        assert_eq!(freenove_mecanum_duties(45, 4095, 0, 0), [0, 5790, 5790, 0]);
        // Exactly the per-side mean of the Freenove duties when none saturates.
        assert_eq!(
            wheels("CMD_M_MOTOR#30#1000#-60#700"),
            sides((973 + 1971) / 2, (759 - 239) / 2)
        );
    }

    #[test]
    fn mecanum_values_out_of_range_are_rejected() {
        assert_eq!(
            error("CMD_M_MOTOR#181#1500#0#0"),
            ProtocolError::OutOfRange {
                command: "CMD_M_MOTOR",
                field: "left_angle",
                value: 181,
                min: -180,
                max: 180,
            }
        );
        assert!(matches!(
            error("CMD_M_MOTOR#0#4096#0#0"),
            ProtocolError::OutOfRange {
                field: "left_speed",
                ..
            }
        ));
        // The speed is a magnitude: the direction is given by the angle.
        assert!(matches!(
            error("CMD_M_MOTOR#0#-1500#0#0"),
            ProtocolError::OutOfRange {
                field: "left_speed",
                ..
            }
        ));
        assert!(matches!(
            error("CMD_M_MOTOR#0#0#-181#0"),
            ProtocolError::OutOfRange {
                field: "right_angle",
                ..
            }
        ));
        assert!(matches!(
            error("CMD_M_MOTOR#0#1500#0"),
            ProtocolError::MissingField {
                command: "CMD_M_MOTOR",
                field: "right_speed",
            }
        ));
        // With `speed2 = 0`, the mecanum fields are range-checked as usual.
        assert!(matches!(
            error("CMD_CAR_ROTATE#181#1500#0#0"),
            ProtocolError::OutOfRange {
                command: "CMD_CAR_ROTATE",
                field: "left_angle",
                ..
            }
        ));
    }

    /// Lines sent by `Client/Main.py` with `Rotate_Flag = 0` ("Rotate-Off").
    #[test]
    fn car_rotate_mode_stops_the_rover() {
        for line in [
            "CMD_CAR_ROTATE#0#0#0#1500",    // W
            "CMD_CAR_ROTATE#0#0#180#1500",  // S
            "CMD_CAR_ROTATE#0#0#90#1500",   // A
            "CMD_CAR_ROTATE#0#0#-90#1500",  // D
            "CMD_CAR_ROTATE#0#0#135#1500",  // Q, E and Z
            "CMD_CAR_ROTATE#0#0#-135#1500", // X
            "CMD_CAR_ROTATE#0#0#0#0",       // key release (`R_Stop`)
            // Out-of-range fields still stop the rover when `speed2 != 0`:
            // ignoring the line would keep the previous drive running.
            "CMD_CAR_ROTATE#0#0#90#5000",
            "CMD_CAR_ROTATE#0#0#270#-1500",
            "CMD_CAR_ROTATE#999#99999#0#1500",
        ] {
            assert_eq!(parse_line(line), Ok(Some(Command::Stop)), "{line}");
        }
    }

    #[test]
    fn car_rotate_without_rotation_is_a_mecanum_order() {
        // `speed2 = 0` takes the reference server's mecanum branch (never
        // sent by the PC client, handled the same way for consistency).
        assert_eq!(wheels("CMD_CAR_ROTATE#0#1500#0#0"), sides(1500, 1500));
        assert_eq!(wheels("CMD_CAR_ROTATE#45#1500#90#0"), sides(1060, 1060));
    }

    // ----- CMD_SERVO -----

    #[test]
    fn servo_angles_are_centered_on_90_degrees() {
        let mut session = Session::new();
        assert_eq!(
            session.handle_line("CMD_SERVO#0#120"),
            Ok(Some(Command::PointHead(HeadPose {
                pan: Angle::from_degrees(30.0).unwrap(),
                tilt: Angle::CENTER,
            })))
        );
        // The pan angle is remembered when the tilt moves.
        assert_eq!(
            session.handle_line("CMD_SERVO#1#0"),
            Ok(Some(Command::PointHead(HeadPose {
                pan: Angle::from_degrees(30.0).unwrap(),
                tilt: Angle::from_degrees(-90.0).unwrap(),
            })))
        );
        assert_eq!(session.head().tilt.degrees(), -90.0);
    }

    #[test]
    fn fresh_session_centers_the_other_axis() {
        assert_eq!(
            parse_line("CMD_SERVO#1#180"),
            Ok(Some(Command::PointHead(HeadPose {
                pan: Angle::CENTER,
                tilt: Angle::from_degrees(90.0).unwrap(),
            })))
        );
    }

    #[test]
    fn servo_errors() {
        assert!(matches!(
            error("CMD_SERVO#0#181"),
            ProtocolError::OutOfRange { field: "angle", .. }
        ));
        assert!(matches!(
            error("CMD_SERVO#0#-1"),
            ProtocolError::OutOfRange { field: "angle", .. }
        ));
        assert!(matches!(
            error("CMD_SERVO#2#90"),
            ProtocolError::Unsupported { .. }
        ));
        assert!(matches!(
            error("CMD_SERVO#8#90"),
            ProtocolError::OutOfRange { field: "servo", .. }
        ));
        assert!(matches!(
            error("CMD_SERVO#0"),
            ProtocolError::MissingField { field: "angle", .. }
        ));
    }

    #[test]
    fn failed_line_leaves_the_session_unchanged() {
        let mut session = Session::new();
        session.handle_line("CMD_SERVO#0#100").unwrap();
        let before = session.head();
        assert!(session.handle_line("CMD_SERVO#1#999").is_err());
        assert_eq!(session.head(), before);
    }

    // ----- CMD_MODE -----

    #[test]
    fn mode_numbers_and_client_words() {
        let cases = [
            ("CMD_MODE#0", Command::Stop),
            ("CMD_MODE#1", Command::SetMode(ModeKind::LightFollowing)),
            ("CMD_MODE#2", Command::SetMode(ModeKind::LineFollowing)),
            ("CMD_MODE#3", Command::SetMode(ModeKind::ObstacleAvoidance)),
            ("CMD_MODE#one", Command::Stop),
            ("CMD_MODE#two", Command::SetMode(ModeKind::LightFollowing)),
            (
                "CMD_MODE#three",
                Command::SetMode(ModeKind::ObstacleAvoidance),
            ),
            ("CMD_MODE#four", Command::SetMode(ModeKind::LineFollowing)),
        ];
        for (line, expected) in cases {
            assert_eq!(parse_line(line), Ok(Some(expected)), "{line}");
        }
    }

    #[test]
    fn invalid_modes_are_rejected() {
        assert!(matches!(
            error("CMD_MODE#4"),
            ProtocolError::OutOfRange { .. }
        ));
        assert!(matches!(
            error("CMD_MODE#five"),
            ProtocolError::InvalidNumber { .. }
        ));
        assert!(matches!(
            error("CMD_MODE"),
            ProtocolError::MissingField { .. }
        ));
    }

    // ----- Indicators -----

    #[test]
    fn buzzer() {
        assert_eq!(
            parse_line("CMD_BUZZER#1"),
            Ok(Some(Command::SetBuzzer(true)))
        );
        assert_eq!(
            parse_line("CMD_BUZZER#0"),
            Ok(Some(Command::SetBuzzer(false)))
        );
        assert!(matches!(
            error("CMD_BUZZER#2"),
            ProtocolError::OutOfRange { .. }
        ));
        assert!(matches!(
            error("CMD_BUZZER"),
            ProtocolError::MissingField { .. }
        ));
    }

    #[test]
    fn led_colour_applies_to_the_whole_strip() {
        assert_eq!(
            parse_line("CMD_LED#1#255#0#128"),
            Ok(Some(Command::SetLeds(Rgb::new(255, 0, 128))))
        );
        assert_eq!(
            parse_line("CMD_LED#128#0#0#0"),
            Ok(Some(Command::SetLeds(Rgb::OFF)))
        );
        // Empty mask: no LED selected, nothing to do.
        assert_eq!(parse_line("CMD_LED#0#255#255#255"), Ok(None));
        assert!(matches!(
            error("CMD_LED#1#256#0#0"),
            ProtocolError::OutOfRange { field: "red", .. }
        ));
        assert!(matches!(
            error("CMD_LED#256#0#0#0"),
            ProtocolError::OutOfRange { field: "mask", .. }
        ));
        assert!(matches!(
            error("CMD_LED#1#0#0"),
            ProtocolError::MissingField { field: "blue", .. }
        ));
    }

    #[test]
    fn led_modes() {
        assert_eq!(
            parse_line("CMD_LED_MOD#0"),
            Ok(Some(Command::SetLeds(Rgb::OFF)))
        );
        assert_eq!(parse_line("CMD_LED_MOD#1"), Ok(None));
        assert!(matches!(
            error("CMD_LED_MOD#3"),
            ProtocolError::Unsupported { .. }
        ));
        assert!(matches!(
            error("CMD_LED_MOD#6"),
            ProtocolError::OutOfRange { .. }
        ));
    }

    // ----- Generic -----

    #[test]
    fn blank_lines_are_ignored_and_unknown_commands_rejected() {
        assert_eq!(parse_line(""), Ok(None));
        assert_eq!(parse_line(" \r"), Ok(None));
        assert_eq!(
            error("CMD_CLOSE"),
            ProtocolError::UnknownCommand("CMD_CLOSE".into())
        );
        // Names are case-sensitive, as in the reference server.
        assert!(matches!(
            error("cmd_motor#0#0#0#0"),
            ProtocolError::UnknownCommand(_)
        ));
        assert!(matches!(error("#1#2"), ProtocolError::UnknownCommand(_)));
    }

    #[test]
    fn errors_have_english_messages() {
        assert_eq!(
            error("CMD_BUZZER#7").to_string(),
            "CMD_BUZZER: field `state` = 7 is outside 0..=1"
        );
    }

    // ----- Telemetry -----

    fn telemetry() -> Telemetry {
        Telemetry {
            at: Timestamp::default(),
            state: RoverState::Idle,
            battery: Some(Voltage::from_millivolts(7_405)),
            distance: Some(Some(Distance::from_mm(253))),
            line: Some(LineReading::new(true, false, true)),
            light: Some(LightReading {
                left: Voltage::from_millivolts(1_234),
                right: Voltage::from_millivolts(5),
            }),
            wheels: WheelSpeeds::STOPPED,
        }
    }

    #[test]
    fn telemetry_requests_produce_no_command() {
        for line in ["CMD_POWER", "CMD_SONIC#1", "CMD_LIGHT#0", "CMD_LINE"] {
            assert_eq!(parse_line(line), Ok(None), "{line}");
        }
        assert!(matches!(
            error("CMD_SONIC#2"),
            ProtocolError::OutOfRange { .. }
        ));
    }

    #[test]
    fn nothing_is_reported_without_a_request() {
        let mut session = Session::new();
        assert_eq!(
            session.encode_event(&RoverEvent::Telemetry(telemetry())),
            None
        );
    }

    #[test]
    fn power_is_answered_once_per_request() {
        let mut session = Session::new();
        session.handle_line("CMD_POWER").unwrap();
        let event = RoverEvent::Telemetry(telemetry());
        assert_eq!(
            session.encode_event(&event).as_deref(),
            Some("CMD_POWER#7.41\n")
        );
        assert_eq!(session.encode_event(&event), None);
    }

    #[test]
    fn power_request_waits_for_a_known_voltage() {
        let mut session = Session::new();
        session.handle_line("CMD_POWER").unwrap();
        let mut unknown = telemetry();
        unknown.battery = None;
        assert_eq!(session.encode_event(&RoverEvent::Telemetry(unknown)), None);
        assert!(
            session
                .encode_event(&RoverEvent::Telemetry(telemetry()))
                .is_some()
        );
    }

    #[test]
    fn subscriptions_are_periodic_until_cancelled() {
        let mut session = Session::new();
        session.handle_line("CMD_SONIC#1").unwrap();
        session.handle_line("CMD_LIGHT#1").unwrap();
        session.handle_line("CMD_LINE#1").unwrap();
        let event = RoverEvent::Telemetry(telemetry());
        let expected = "CMD_SONIC#25.30\nCMD_LIGHT#1.23#0.01\nCMD_LINE#1#0#1\n";
        assert_eq!(session.encode_event(&event).as_deref(), Some(expected));
        assert_eq!(session.encode_event(&event).as_deref(), Some(expected));
        session.handle_line("CMD_SONIC#0").unwrap();
        session.handle_line("CMD_LIGHT#0").unwrap();
        session.handle_line("CMD_LINE#0").unwrap();
        assert_eq!(session.encode_event(&event), None);
    }

    #[test]
    fn missing_echo_is_not_reported() {
        let mut session = Session::new();
        session.handle_line("CMD_SONIC").unwrap();
        let mut no_echo = telemetry();
        no_echo.distance = Some(None);
        assert_eq!(session.encode_event(&RoverEvent::Telemetry(no_echo)), None);
    }

    #[test]
    fn stateless_encoding_reports_everything_and_battery_alerts() {
        let text = encode_event(&RoverEvent::Telemetry(telemetry())).unwrap();
        assert!(text.starts_with("CMD_POWER#7.41\nCMD_SONIC#25.30\n"));
        assert_eq!(text.lines().count(), 4);
        assert_eq!(
            encode_event(&RoverEvent::BatteryLow(Voltage::from_millivolts(6_400))).as_deref(),
            Some("CMD_POWER#6.40\n")
        );
        assert_eq!(
            encode_event(&RoverEvent::StateChanged {
                from: RoverState::Idle,
                to: RoverState::ShuttingDown,
                at: Timestamp::default(),
            }),
            None
        );
    }

    #[test]
    fn number_formatting_is_exact() {
        assert_eq!(format_volts(Voltage::from_millivolts(0)), "0.00");
        assert_eq!(format_volts(Voltage::from_millivolts(8_399)), "8.40");
        assert_eq!(format_volts(Voltage::from_millivolts(12_004)), "12.00");
        assert_eq!(format_centimeters(Distance::from_mm(0)), "0.00");
        assert_eq!(format_centimeters(Distance::from_mm(3_000)), "300.00");
        assert_eq!(format_centimeters(Distance::from_mm(7)), "0.70");
    }

    // ----- LineBuffer -----

    fn collect(buffer: &mut LineBuffer, chunks: &[&[u8]]) -> Vec<Result<String, ProtocolError>> {
        let mut out = Vec::new();
        for chunk in chunks {
            buffer.push(chunk, |line| out.push(line.map(str::to_owned)));
        }
        out
    }

    #[test]
    fn several_lines_in_one_packet() {
        let mut buffer = LineBuffer::new(64);
        let lines = collect(&mut buffer, &[b"CMD_POWER\nCMD_BUZZER#1\r\nCMD_MODE#3\n"]);
        assert_eq!(
            lines,
            [
                Ok("CMD_POWER".to_owned()),
                Ok("CMD_BUZZER#1".to_owned()),
                Ok("CMD_MODE#3".to_owned()),
            ]
        );
        assert_eq!(buffer.pending_len(), 0);
    }

    #[test]
    fn line_split_between_reads_is_reassembled() {
        let mut buffer = LineBuffer::new(64);
        let lines = collect(&mut buffer, &[b"CMD_MOT", b"OR#1#2", b"#3#4\r", b"\nCMD_"]);
        assert_eq!(lines, [Ok("CMD_MOTOR#1#2#3#4".to_owned())]);
        assert_eq!(buffer.pending_len(), 4);
        // Byte by byte.
        let mut buffer = LineBuffer::new(64);
        let bytes = b"CMD_SONIC#1\n";
        let chunks: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(
            collect(&mut buffer, &chunks),
            [Ok("CMD_SONIC#1".to_owned())]
        );
    }

    #[test]
    fn endless_line_is_bounded_and_reported_once() {
        let mut buffer = LineBuffer::new(10);
        let lines = collect(
            &mut buffer,
            &[b"0123456789a", b"bcdef", b"ghi\nCMD_POWER\n"],
        );
        assert_eq!(
            lines,
            [
                Err(ProtocolError::LineTooLong { max: 10 }),
                Ok("CMD_POWER".to_owned()),
            ]
        );
        assert_eq!(buffer.pending_len(), 0);
    }

    #[test]
    fn line_of_exactly_the_limit_is_accepted() {
        let mut buffer = LineBuffer::new(8);
        let lines = collect(&mut buffer, &[b"12345678\n123456789\n"]);
        assert_eq!(
            lines,
            [
                Ok("12345678".to_owned()),
                Err(ProtocolError::LineTooLong { max: 8 }),
            ]
        );
    }

    #[test]
    fn trailing_cr_is_not_counted_in_the_limit() {
        let mut buffer = LineBuffer::new(8);
        let lines = collect(&mut buffer, &[b"12345678\r\n123456789\r\n"]);
        assert_eq!(
            lines,
            [
                Ok("12345678".to_owned()),
                Err(ProtocolError::LineTooLong { max: 8 }),
            ]
        );
        // `\r` and `\n` in different reads.
        let lines = collect(&mut buffer, &[b"12345678\r", b"\n"]);
        assert_eq!(lines, [Ok("12345678".to_owned())]);
        // A `\r` followed by more text is an ordinary byte.
        let lines = collect(&mut buffer, &[b"12345678\r", b"x\n"]);
        assert_eq!(lines, [Err(ProtocolError::LineTooLong { max: 8 })]);
        assert_eq!(buffer.pending_len(), 0);
    }

    #[test]
    fn invalid_utf8_is_reported_and_skipped() {
        let mut buffer = LineBuffer::new(16);
        let lines = collect(&mut buffer, &[b"\xff\xfe\nCMD_POWER\n"]);
        assert_eq!(
            lines,
            [Err(ProtocolError::InvalidUtf8), Ok("CMD_POWER".to_owned()),]
        );
    }

    #[test]
    fn empty_lines_are_passed_through() {
        let mut buffer = LineBuffer::new(16);
        let lines = collect(&mut buffer, &[b"\n\r\n"]);
        assert_eq!(lines, [Ok(String::new()), Ok(String::new())]);
    }
}
