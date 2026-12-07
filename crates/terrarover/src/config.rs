//! Configuration file of the binary (TOML, `docs/architecture.md` § 12).
//!
//! One file, split into the configurations of each crate without any
//! translation layer: the keys are the `serde` field names of
//! [`RoverConfig`] (section `[rover]`), [`HardwareConfig`] (`[hardware]`)
//! and of the binary's own sections (`[remote]`, `[runtime]`, `[log]`).
//! Every key may be omitted and takes its default value, except
//! `hardware.board.pcb_version`, required when the real hardware is used.
//!
//! Durations are strings made of an integer and a unit (`"50ms"`, `"2s"`,
//! `"10us"`, see [`terrarover_core::config::parse_duration`]): the default
//! `serde` form `{ secs, nanos }` made a wrong number of zeros in a safety
//! timeout too easy. Every section rejects unknown keys
//! (`deny_unknown_fields`, here and in the core and hardware crates): a
//! misspelt safety setting must stop the start-up, not silently fall back
//! to its default. The commented reference file is
//! `config/terrarover.example.toml`.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde::Deserialize;
use terrarover_core::RoverConfig;
use terrarover_hardware::HardwareConfig;
use terrarover_remote::freenove::{
    CommandServerConfig, DEFAULT_COMMAND_PORT, DEFAULT_VIDEO_PORT, TcpKeepalive, VideoServerConfig,
};

/// Default location of the configuration file on the rover.
pub const DEFAULT_PATH: &str = "/etc/terrarover/terrarover.toml";

/// Whole configuration file.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Behaviour of the core (timings, thresholds, modes).
    pub rover: RoverConfig,
    /// Hardware description; required unless running with `--sim`.
    pub hardware: Option<HardwareConfig>,
    /// Network servers.
    pub remote: RemoteConfig,
    /// Threads and loop watchdog.
    pub runtime: RuntimeConfig,
    /// Logging.
    pub log: LogConfig,
}

impl Config {
    /// Built-in configuration of `run --sim` without `--config`: the
    /// defaults, except that the servers listen on loopback only
    /// ([`RemoteConfig::local_only`]).
    #[must_use]
    pub fn simulation() -> Self {
        Self {
            remote: RemoteConfig::local_only(),
            ..Self::default()
        }
    }

    /// Reads and validates the file at `path`.
    ///
    /// # Errors
    /// The file cannot be read, is not valid TOML, has unknown keys or
    /// inconsistent values.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read configuration file {}", path.display()))?;
        Self::from_toml(&text)
            .with_context(|| format!("invalid configuration file {}", path.display()))
    }

    /// Parses and validates a TOML document.
    ///
    /// # Errors
    /// Invalid TOML, unknown keys or inconsistent values.
    pub fn from_toml(text: &str) -> anyhow::Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Checks the consistency of every section (the hardware section is
    /// checked only if present).
    ///
    /// # Errors
    /// The first inconsistent setting found.
    pub fn validate(&self) -> anyhow::Result<()> {
        self.rover.validate().context("[rover]")?;
        if let Some(hardware) = &self.hardware {
            hardware.validate().context("[hardware]")?;
        }
        self.remote.validate().context("[remote]")?;
        self.runtime.validate(&self.rover).context("[runtime]")?;
        Ok(())
    }

    /// Hardware section, required on the real rover.
    ///
    /// # Errors
    /// The `[hardware]` section is absent.
    pub fn hardware(&self) -> anyhow::Result<&HardwareConfig> {
        match &self.hardware {
            Some(hardware) => Ok(hardware),
            None => bail!(
                "the [hardware] section (at least hardware.board.pcb_version) is required \
                 without --sim"
            ),
        }
    }
}

/// Network servers of the Freenove protocol (ADR 0009).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteConfig {
    /// Start the command server.
    pub enabled: bool,
    /// Listening address of the command server (port 5000).
    pub command_address: SocketAddr,
    /// Start the video server (also requires an enabled camera).
    pub video_enabled: bool,
    /// Listening address of the video server (port 8000).
    pub video_address: SocketAddr,
    /// A command client silent for longer is considered lost; zero disables
    /// the check (the Freenove client polls the battery every 60 s).
    #[serde(with = "terrarover_core::config::duration_format")]
    pub idle_timeout: Duration,
    /// Longest blocking write to a client before it is dropped.
    #[serde(with = "terrarover_core::config::duration_format")]
    pub write_timeout: Duration,
    /// TCP keepalive of the command client: silence before the first probe
    /// (whole seconds, rounded up); zero disables keepalive. Detects a
    /// half-open connection (Wi-Fi lost) in
    /// `keepalive_idle + keepalive_interval × keepalive_count`.
    #[serde(with = "terrarover_core::config::duration_format")]
    pub keepalive_idle: Duration,
    /// Delay between two keepalive probes (whole seconds, rounded up).
    #[serde(with = "terrarover_core::config::duration_format")]
    pub keepalive_interval: Duration,
    /// Unanswered keepalive probes before the connection is dropped.
    pub keepalive_count: u32,
    /// Longest accepted command line, in bytes.
    pub max_line_bytes: usize,
    /// Highest number of video frames sent per second.
    pub max_frame_rate: u32,
    /// After a TRP session ends, the Freenove servers stay closed this long,
    /// so that the browser can reconnect first (ADR 0015 § 7); zero reopens
    /// them at once.
    #[serde(with = "terrarover_core::config::duration_format")]
    pub resume_delay: Duration,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        // `0.0.0.0` like the reference server, which binds the Wi-Fi
        // address: the client runs on another machine of the local network.
        let any = |port| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port));
        let command = CommandServerConfig::default();
        let keepalive = command.keepalive.unwrap_or_default();
        let video = VideoServerConfig::default();
        Self {
            enabled: true,
            command_address: any(DEFAULT_COMMAND_PORT),
            video_enabled: true,
            video_address: any(DEFAULT_VIDEO_PORT),
            idle_timeout: command.idle_timeout.unwrap_or(Duration::ZERO),
            write_timeout: command.write_timeout,
            keepalive_idle: keepalive.idle,
            keepalive_interval: keepalive.interval,
            keepalive_count: keepalive.count,
            max_line_bytes: command.max_line_bytes,
            max_frame_rate: video.max_frame_rate,
            resume_delay: Duration::from_secs(30),
        }
    }
}

/// Largest `TCP_KEEPIDLE` / `TCP_KEEPINTVL` accepted by Linux, in seconds.
const MAX_KEEPALIVE_SECS: u64 = 32_767;

/// Largest `TCP_KEEPCNT` accepted by Linux.
const MAX_KEEPALIVE_COUNT: u32 = 127;

impl RemoteConfig {
    /// Listening addresses of a simulation started without `--config`:
    /// loopback only, since nothing asked for the rover to be reachable
    /// from the network (the protocol has no authentication, ADR 0009).
    #[must_use]
    pub fn local_only() -> Self {
        let local = |port| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        Self {
            command_address: local(DEFAULT_COMMAND_PORT),
            video_address: local(DEFAULT_VIDEO_PORT),
            ..Self::default()
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        ensure!(!self.write_timeout.is_zero(), "write_timeout must be > 0");
        // Checked here because the kernel would only refuse them at the
        // first connection, as a mere warning (keepalive is best effort).
        if !self.keepalive_idle.is_zero() {
            let max = Duration::from_secs(MAX_KEEPALIVE_SECS);
            ensure!(
                self.keepalive_idle <= max,
                "keepalive_idle must be <= {MAX_KEEPALIVE_SECS}s"
            );
            ensure!(
                !self.keepalive_interval.is_zero() && self.keepalive_interval <= max,
                "keepalive_interval must be within 1s..={MAX_KEEPALIVE_SECS}s"
            );
            ensure!(
                (1..=MAX_KEEPALIVE_COUNT).contains(&self.keepalive_count),
                "keepalive_count must be within 1..={MAX_KEEPALIVE_COUNT}"
            );
        }
        ensure!(self.max_line_bytes >= 64, "max_line_bytes must be >= 64");
        ensure!(self.max_frame_rate > 0, "max_frame_rate must be > 0");
        Ok(())
    }

    /// Settings of the command server, polled every `poll_interval`.
    #[must_use]
    pub fn command_server(&self, poll_interval: Duration) -> CommandServerConfig {
        CommandServerConfig {
            poll_interval,
            idle_timeout: (!self.idle_timeout.is_zero()).then_some(self.idle_timeout),
            write_timeout: self.write_timeout,
            max_line_bytes: self.max_line_bytes,
            keepalive: (!self.keepalive_idle.is_zero()).then_some(TcpKeepalive {
                idle: self.keepalive_idle,
                interval: self.keepalive_interval,
                count: self.keepalive_count,
            }),
        }
    }
}

/// Threads of the runtime (`docs/architecture.md` § 10).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    /// The supervisor cuts the actuators when the control loop has not
    /// completed a cycle for this long (250 ms = 5 cycles, ADR 0011).
    #[serde(with = "terrarover_core::config::duration_format")]
    pub loop_watchdog_timeout: Duration,
    /// Period of the supervisor checks and of the repeated cut-off.
    #[serde(with = "terrarover_core::config::duration_format")]
    pub supervisor_period: Duration,
    /// Longest wait for the control loop to finish after `Shutdown`; past
    /// it the actuators are cut and the process exits anyway.
    #[serde(with = "terrarover_core::config::duration_format")]
    pub shutdown_timeout: Duration,
    /// Capacity of the command queue (network, supervisor, signals → control).
    pub command_queue: usize,
    /// Capacity of the event queue (control → network).
    pub event_queue: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            loop_watchdog_timeout: Duration::from_millis(250),
            supervisor_period: Duration::from_millis(50),
            shutdown_timeout: Duration::from_secs(2),
            command_queue: 64,
            event_queue: 64,
        }
    }
}

impl RuntimeConfig {
    fn validate(&self, rover: &RoverConfig) -> anyhow::Result<()> {
        ensure!(
            self.loop_watchdog_timeout > rover.control.period,
            "loop_watchdog_timeout must exceed rover.control.period"
        );
        ensure!(
            !self.supervisor_period.is_zero(),
            "supervisor_period must be > 0"
        );
        ensure!(
            !self.shutdown_timeout.is_zero(),
            "shutdown_timeout must be > 0"
        );
        ensure!(
            self.command_queue > 0 && self.event_queue > 0,
            "queue capacities must be > 0"
        );
        Ok(())
    }
}

/// Logging settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    /// `tracing-subscriber` filter (e.g. `info`, `terrarover=debug,info`);
    /// the `RUST_LOG` environment variable takes precedence.
    pub level: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terrarover_hardware::analog::PcbVersion;

    const EXAMPLE: &str = include_str!("../../../config/terrarover.example.toml");
    const SIM: &str = include_str!("../../../config/sim.toml");

    #[test]
    fn example_file_loads_and_holds_every_default() {
        let config = Config::from_toml(EXAMPLE).unwrap();
        assert_eq!(config.rover, RoverConfig::default());
        assert_eq!(
            config.hardware,
            Some(HardwareConfig::freenove(PcbVersion::V1))
        );
        assert_eq!(config.remote, RemoteConfig::default());
        assert_eq!(config.runtime, RuntimeConfig::default());
        assert_eq!(config.log, LogConfig::default());
    }

    #[test]
    fn simulation_file_loads_without_hardware() {
        let config = Config::from_toml(SIM).unwrap();
        assert!(config.hardware.is_none());
        assert!(config.hardware().is_err());
    }

    #[test]
    fn empty_file_gives_the_defaults() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn minimal_hardware_section() {
        let config = Config::from_toml("[hardware.board]\npcb_version = \"V2\"\n").unwrap();
        assert_eq!(
            config.hardware().unwrap(),
            &HardwareConfig::freenove(PcbVersion::V2)
        );
    }

    #[test]
    fn unknown_keys_and_bad_values_are_rejected() {
        assert!(Config::from_toml("[remot]\nenabled = true\n").is_err());
        assert!(Config::from_toml("[remote]\nenable = true\n").is_err());
        assert!(Config::from_toml("[remote]\ncommand_address = \"nowhere\"\n").is_err());
        assert!(Config::from_toml("[rover.safety]\nmax_speed = 1.5\n").is_err());
        // Hardware section without the mandatory PCB version.
        assert!(Config::from_toml("[hardware.pwm]\nfrequency = 50\n").is_err());
    }

    #[test]
    fn misspelt_keys_of_the_core_and_hardware_sections_are_rejected() {
        // A typo must not silently leave a safety setting at its default.
        for toml in [
            "[rover.safety]\ncommand_timout = \"5s\"\n",
            "[rover.control]\nperiode = \"50ms\"\n",
            "[rover.head]\npan_maxi = 10.0\n",
            "[rover.modes.obstacle]\navoid_distanse = 300\n",
            "[hardware.board]\npcb_version = \"V1\"\ni2c = \"/dev/i2c-1\"\n",
            "[hardware.board]\npcb_version = \"V1\"\n[hardware.pwm]\nadress = 64\n",
            "[hardware.board]\npcb_version = \"V1\"\n[hardware.motors]\n\
             front_left = { forward = 1, backward = 0, extra = 2 }\n",
            "[hardware.board]\npcb_version = \"V1\"\n[hardware.ultrasonic.timing]\nmax_rang = 1\n",
            "[hardware.board]\npcb_version = \"V1\"\n[hardware.camera]\nwidht = 640\n",
        ] {
            let error = Config::from_toml(toml).expect_err(toml);
            assert!(
                format!("{error:#}").contains("unknown field"),
                "{toml}: {error:#}"
            );
        }
    }

    #[test]
    fn durations_need_an_explicit_unit() {
        // Not the default (5 s), so the assertion proves the value was read.
        let config = Config::from_toml("[rover.safety]\ncommand_timeout = \"2s\"\n").unwrap();
        assert_eq!(config.rover.safety.command_timeout, Duration::from_secs(2));
        for toml in [
            "[rover.safety]\ncommand_timeout = 5\n",
            "[rover.safety]\ncommand_timeout = \"5\"\n",
            "[rover.safety]\ncommand_timeout = { secs = 5, nanos = 0 }\n",
        ] {
            assert!(Config::from_toml(toml).is_err(), "{toml}");
        }
    }

    #[test]
    fn cross_field_checks() {
        let error = Config::from_toml("[runtime]\nloop_watchdog_timeout = \"10ms\"\n").unwrap_err();
        assert!(format!("{error:#}").contains("loop_watchdog_timeout"));
        assert!(Config::from_toml("[remote]\nmax_frame_rate = 0\n").is_err());
        assert!(Config::from_toml("[rover.battery]\ncritical = 9000\n").is_err());
    }

    #[test]
    fn zero_idle_timeout_disables_the_check() {
        let remote = RemoteConfig {
            idle_timeout: Duration::ZERO,
            ..RemoteConfig::default()
        };
        assert_eq!(
            remote
                .command_server(Duration::from_millis(50))
                .idle_timeout,
            None
        );
        assert_eq!(
            RemoteConfig::default()
                .command_server(Duration::from_millis(50))
                .idle_timeout,
            Some(Duration::from_secs(75))
        );
    }

    #[test]
    fn keepalive_defaults_and_disabling() {
        let server = RemoteConfig::default().command_server(Duration::from_millis(50));
        assert_eq!(server.keepalive, Some(TcpKeepalive::default()));
        let config = Config::from_toml(
            "[remote]\nkeepalive_idle = \"10s\"\nkeepalive_interval = \"2s\"\n\
             keepalive_count = 4\n",
        )
        .unwrap();
        assert_eq!(
            config
                .remote
                .command_server(Duration::from_millis(50))
                .keepalive,
            Some(TcpKeepalive {
                idle: Duration::from_secs(10),
                interval: Duration::from_secs(2),
                count: 4,
            })
        );
        let config = Config::from_toml("[remote]\nkeepalive_idle = \"0s\"\n").unwrap();
        assert_eq!(
            config
                .remote
                .command_server(Duration::from_millis(50))
                .keepalive,
            None
        );
    }

    #[test]
    fn keepalive_values_outside_the_kernel_limits_are_rejected() {
        for toml in [
            "[remote]\nkeepalive_interval = \"0s\"\n",
            "[remote]\nkeepalive_count = 0\n",
            "[remote]\nkeepalive_count = 128\n",
            "[remote]\nkeepalive_idle = \"32768s\"\n",
        ] {
            let error = Config::from_toml(toml).expect_err(toml);
            assert!(
                format!("{error:#}").contains("keepalive"),
                "{toml}: {error:#}"
            );
        }
        // Irrelevant once keepalive is disabled.
        assert!(
            Config::from_toml("[remote]\nkeepalive_idle = \"0s\"\nkeepalive_count = 0\n").is_ok()
        );
    }

    #[test]
    fn simulation_defaults_listen_on_loopback_only() {
        let config = Config::simulation();
        assert!(config.remote.command_address.ip().is_loopback());
        assert!(config.remote.video_address.ip().is_loopback());
        assert_eq!(config.remote.command_address.port(), DEFAULT_COMMAND_PORT);
        assert_eq!(config.remote.video_address.port(), DEFAULT_VIDEO_PORT);
        assert_eq!(
            Config {
                remote: RemoteConfig::default(),
                ..config
            },
            Config::default()
        );
    }

    #[test]
    fn missing_file_is_reported_with_its_path() {
        let error = Config::load(Path::new("/nonexistent/terrarover.toml")).unwrap_err();
        assert!(error.to_string().contains("/nonexistent/terrarover.toml"));
    }
}
