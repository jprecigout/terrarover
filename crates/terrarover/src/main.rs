//! `terrarover` command line.
//!
//! ```text
//! terrarover run [--config PATH] [--sim] [--no-banner]   drive the rover (or the simulation)
//! terrarover stop [--config PATH]                       cut every PCA9685 output and exit
//! terrarover keygen [--output PATH [--force]]            new key of the browser client
//! terrarover --help | --version
//! ```
//!
//! `run` reads the configuration (default `/etc/terrarover/terrarover.toml`;
//! with `--sim` and no `--config`, the built-in defaults listening on
//! loopback only), sets up logging,
//! builds the adapters and runs until SIGINT/SIGTERM. `stop` is the
//! out-of-process safety net used by systemd (`ExecStartPre` and
//! `ExecStopPost`, safety layer 7 of ADR 0007): it writes `ALL_LED_OFF_H`
//! through its own I²C descriptor, whatever state the main process left the
//! board in.
//!
//! `keygen` draws the pre-shared key of the browser client (ADR 0015 § 3):
//! printed in base64, or written to a new file readable by its owner only.
//!
//! `run` and `--help` start with the banner of [`terrarover::banner`] (ASCII
//! art on a terminal, a single line otherwise); `stop` never shows it, its
//! output stays concise for the systemd journal.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use terrarover::banner::{Banner, Environment, Presentation, RunMode};
use terrarover::config::{self, Config};
use terrarover::runtime::{Runtime, SignalHandler};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
Usage:
  terrarover run [--config PATH] [--sim] [--no-banner]
  terrarover stop [--config PATH]
  terrarover keygen [--output PATH [--force]]
  terrarover --help | --version

Subcommands:
  run     Drive the rover until SIGINT or SIGTERM.
  stop    Cut every PCA9685 output (motors and servos) and exit.
  keygen  Draw a new pre-shared key for the browser client (TRP): printed
          in base64, or written to PATH with mode 600.

Options:
  -c, --config PATH  Configuration file (default /etc/terrarover/terrarover.toml;
                     with --sim and no --config, built-in defaults
                     listening on 127.0.0.1 only).
      --sim          Use the simulated adapters instead of the hardware
                     (builds with the `sim` feature only).
      --no-banner    Do not print the start-up banner of `run` (a single
                     \"starting\" log line is written instead).
  -o, --output PATH  (keygen) Write the key to PATH instead of printing it;
                     refused if PATH exists, unless --force.
      --force        (keygen) Overwrite PATH.
  -h, --help         Print this help.
  -V, --version      Print the version.

The RUST_LOG environment variable overrides the log filter of the configuration.
NO_COLOR (non-empty) or TERM=dumb disables the colours of the banner and logs.";

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cli {
    /// `run`.
    Run {
        /// `--config`.
        config: Option<PathBuf>,
        /// `--sim`.
        sim: bool,
        /// `false` with `--no-banner`.
        banner: bool,
    },
    /// `stop`.
    Stop {
        /// `--config`.
        config: Option<PathBuf>,
    },
    /// `keygen`.
    Keygen {
        /// `--output`.
        output: Option<PathBuf>,
        /// `--force`.
        force: bool,
    },
    /// `--help`.
    Help,
    /// `--version`.
    Version,
}

/// Parses the arguments (without the program name).
fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Cli, lexopt::Error> {
    use lexopt::prelude::*;

    let mut parser = lexopt::Parser::from_args(args);
    let mut subcommand: Option<String> = None;
    let mut config = None;
    let mut sim = false;
    let mut banner = true;
    let mut output = None;
    let mut force = false;
    while let Some(arg) = parser.next()? {
        match arg {
            Short('h') | Long("help") => return Ok(Cli::Help),
            Short('V') | Long("version") => return Ok(Cli::Version),
            Short('c') | Long("config") => config = Some(PathBuf::from(parser.value()?)),
            Long("sim") => sim = true,
            Long("no-banner") => banner = false,
            Short('o') | Long("output") => output = Some(PathBuf::from(parser.value()?)),
            Long("force") => force = true,
            Value(value) if subcommand.is_none() => subcommand = Some(value.string()?),
            _ => return Err(arg.unexpected()),
        }
    }
    let keygen = subcommand.as_deref() == Some("keygen");
    if !keygen && (output.is_some() || force) {
        return Err("--output and --force are only valid with `keygen`".into());
    }
    match subcommand.as_deref() {
        Some("keygen") if config.is_some() || sim || !banner => {
            Err("`keygen` takes only --output and --force".into())
        }
        Some("keygen") if force && output.is_none() => Err("--force needs --output".into()),
        Some("keygen") => Ok(Cli::Keygen { output, force }),
        Some("run") => Ok(Cli::Run {
            config,
            sim,
            banner,
        }),
        Some("stop") if sim => Err("--sim is only valid with `run`".into()),
        Some("stop") if !banner => Err("--no-banner is only valid with `run`".into()),
        Some("stop") => Ok(Cli::Stop { config }),
        Some(other) => Err(format!("unknown subcommand `{other}`").into()),
        None => Err("missing subcommand (`run`, `stop` or `keygen`)".into()),
    }
}

fn main() -> ExitCode {
    let cli = match parse_args(std::env::args_os().skip(1)) {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("error: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match cli {
        Cli::Help => {
            let stdout = std::io::stdout();
            let header =
                Banner::current(None).render(Presentation::select(&Environment::detect(&stdout)));
            println!("{header}\n{USAGE}");
            Ok(())
        }
        Cli::Version => {
            println!("{}", Banner::current(None).version_output());
            Ok(())
        }
        Cli::Run {
            config,
            sim,
            banner,
        } => run(config.as_deref(), sim, banner),
        Cli::Stop { config } => stop(config.as_deref()),
        Cli::Keygen { output, force } => keygen(output.as_deref(), force),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // `{:#}` prints the whole context chain on one line.
            tracing::error!("{error:#}");
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Loads the configuration; with `--sim`, a missing `--config` means the
/// built-in simulation defaults ([`Config::simulation`], loopback only).
fn load_config(path: Option<&Path>, sim: bool) -> anyhow::Result<Config> {
    match (path, sim) {
        (Some(path), _) => Config::load(path),
        (None, true) => Ok(Config::simulation()),
        (None, false) => Config::load(Path::new(config::DEFAULT_PATH)),
    }
}

/// Installs the global `tracing` subscriber (stderr, journald-friendly).
fn init_logging(config: &Config) -> anyhow::Result<()> {
    let filter = match EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(_) => EnvFilter::try_new(&config.log.level)
            .with_context(|| format!("invalid log.level {:?}", config.log.level))?,
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        // No colour codes in the systemd journal or in a pipe, nor with
        // NO_COLOR / TERM=dumb: same rules as the banner.
        .with_ansi(Presentation::select(&Environment::detect(&std::io::stderr())).is_colored())
        .with_thread_names(true)
        .try_init()
        .map_err(|error| anyhow::anyhow!("cannot install the logger: {error}"))
}

/// Announces the start of `run`, before any thread is started.
///
/// On a terminal (and without `--no-banner`), the ASCII art goes to stderr;
/// otherwise (systemd journal, pipe, `--no-banner`) a single `tracing`
/// message replaces it, so the journal keeps one event per line. Purely
/// cosmetic: no delay, and a failed write is ignored (it must never prevent
/// the rover from starting, nor its safety chain from being set up).
fn announce(mode: RunMode, show_banner: bool) {
    let banner = Banner::current(Some(mode));
    let stderr = std::io::stderr();
    match Presentation::select(&Environment::detect(&stderr)) {
        art @ Presentation::Art { .. } if show_banner => {
            // One `write_all` on the locked handle: the art is not
            // interleaved with anything else.
            let _ = stderr.lock().write_all(banner.render(art).as_bytes());
        }
        _ => tracing::info!("{}", banner.one_line()),
    }
}

/// `run`: build the adapters, start the runtime, wait for a signal.
fn run(path: Option<&Path>, sim: bool, show_banner: bool) -> anyhow::Result<()> {
    // Checked first: a configuration error would hide the real problem.
    if sim && !cfg!(feature = "sim") {
        anyhow::bail!(NO_SIM_SUPPORT);
    }
    let config = load_config(path, sim)?;
    init_logging(&config)?;
    // After the logger (the non-terminal form is a log message), before
    // the signal handler and the threads.
    announce(RunMode::from_sim_flag(sim), show_banner);
    // Installed before any thread starts, so that a signal received during
    // start-up is not lost (it is handled once the runtime runs).
    let mut signals = SignalHandler::install()?;
    if sim {
        run_sim(&config, &mut signals)
    } else {
        let parts = hardware::compose(&config)?;
        Runtime::start(parts, &config)?.run_until_signal(&mut signals)
    }
}

#[cfg(feature = "sim")]
fn run_sim(config: &Config, signals: &mut SignalHandler) -> anyhow::Result<()> {
    let composition = terrarover::sim::compose()?;
    let result = Runtime::start(composition.parts, config)?.run_until_signal(signals);
    // The clock pump stops after the runtime (declared order is irrelevant:
    // the runtime is already consumed here).
    drop(composition.clock_pump);
    result
}

/// Error of `run --sim` on a build without the `sim` feature (the default:
/// the binary deployed on the Pi carries no simulation, ADR 0002).
const NO_SIM_SUPPORT: &str = "this build has no simulation support: rebuild with \
    `cargo build -p terrarover --features sim` (or `cargo run -p terrarover --features sim -- run --sim`)";

#[cfg(not(feature = "sim"))]
fn run_sim(_config: &Config, _signals: &mut SignalHandler) -> anyhow::Result<()> {
    // Unreachable in practice: `run` refuses `--sim` before getting here.
    anyhow::bail!(NO_SIM_SUPPORT)
}

/// `keygen`: draws a pre-shared key for the browser client (ADR 0015 § 3).
///
/// Without `--output`, the key is printed (to be typed in the browser or
/// redirected by the operator); with it, written to a new file with mode 600.
fn keygen(output: Option<&Path>, force: bool) -> anyhow::Result<()> {
    let psk = terrarover::secrets::generate_psk()?;
    match output {
        None => println!("{}", psk.to_base64().as_str()),
        Some(path) => {
            terrarover::secrets::write_psk(path, &psk, force)?;
            println!(
                "key written to {} (mode 600): give it to the service account \
                 (`chown terrarover:terrarover`), and paste its content in the browser",
                path.display()
            );
        }
    }
    Ok(())
}

/// `stop`: cut every PCA9685 output from a fresh process.
///
/// This is the last safety layer (`ExecStopPost=`, ADR 0007): it must cut
/// the outputs even when the configuration file is unreadable, misspelt or
/// lacks its `[hardware]` section (e.g. edited while the rover was
/// running). In that case it falls back to the reference bus and address of
/// the Freenove board (`/dev/i2c-1`, `0x40`), cuts, and still exits with an
/// error so that the configuration problem is reported (and `ExecStartPre=`
/// prevents the start).
fn stop(path: Option<&Path>) -> anyhow::Result<()> {
    let (config, config_error) = match load_config(path, false) {
        Ok(config) => (config, None),
        Err(error) => (Config::default(), Some(error)),
    };
    // Best effort: a logging problem must not prevent the cut-off.
    if let Err(error) = init_logging(&config) {
        eprintln!("warning: {error:#}");
    }
    let (hardware, config_error) = match (config_error, config.hardware()) {
        (None, Ok(hardware)) => (hardware.clone(), None),
        (Some(error), _) | (None, Err(error)) => {
            tracing::error!(
                "{error:#}; cutting the outputs with the default I²C bus and PCA9685 address"
            );
            // The PCB version only matters for the ADC, not for the cut-off.
            let fallback = terrarover_hardware::HardwareConfig::freenove(
                terrarover_hardware::analog::PcbVersion::V1,
            );
            (fallback, Some(error))
        }
    };
    let cut = hardware::cut_all(&hardware);
    match (cut, config_error) {
        (Ok(()), None) => {
            tracing::info!("all PCA9685 outputs cut");
            Ok(())
        }
        (Ok(()), Some(error)) => {
            tracing::info!("all PCA9685 outputs cut (default bus and address)");
            Err(error.context("outputs cut with the default bus and address"))
        }
        (Err(cut_error), None) => Err(cut_error),
        (Err(cut_error), Some(error)) => {
            Err(error.context(format!("the fallback cut-off failed too: {cut_error:#}")))
        }
    }
}

/// Hardware composition (Linux only).
#[cfg(target_os = "linux")]
mod hardware {
    use std::sync::Arc;

    use anyhow::Context;
    use linux_embedded_hal::I2cdev;
    use terrarover::config::Config;
    use terrarover::runtime::RuntimeParts;
    use terrarover_core::ports::{Clock, EmergencyStop, MonotonicClock};
    use terrarover_core::safety::TripFlag;
    use terrarover_hardware::HardwareConfig;
    use terrarover_hardware::builder::HardwareBuilder;
    use terrarover_hardware::chips::Pca9685;
    use terrarover_hardware::emergency::PcaEmergencyStop;

    /// Builds every Linux adapter from the `[hardware]` section.
    pub(super) fn compose(config: &Config) -> anyhow::Result<RuntimeParts> {
        let hardware = config.hardware()?;
        let trip_flag = Arc::new(TripFlag::new());
        let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::new());
        let ports = HardwareBuilder::new(hardware.clone(), Arc::clone(&trip_flag))
            .clock(clock)
            .build()
            .context("hardware initialisation failed")?;
        Ok(RuntimeParts {
            rover: ports.rover,
            indicators: ports.indicators,
            camera: ports.camera,
            capture: hardware.camera.settings(),
            trip_flag,
            observers: Vec::new(),
        })
    }

    /// Writes `ALL_LED_OFF_H` on a dedicated descriptor, without
    /// reconfiguring the chip (same path as the emergency stop).
    pub(super) fn cut_all(hardware: &HardwareConfig) -> anyhow::Result<()> {
        let path = &hardware.board.i2c_bus;
        let bus = I2cdev::new(path).with_context(|| format!("cannot open {}", path.display()))?;
        PcaEmergencyStop::new(Pca9685::attach(
            bus,
            hardware.pwm.address,
            hardware.pwm.frequency,
        ))
        .cut_all()
        .context("cannot cut the PCA9685 outputs")
    }
}

/// Hardware composition placeholder on non-Linux hosts.
#[cfg(not(target_os = "linux"))]
mod hardware {
    use anyhow::bail;
    use terrarover::config::Config;
    use terrarover::runtime::RuntimeParts;
    use terrarover_hardware::HardwareConfig;

    pub(super) fn compose(_config: &Config) -> anyhow::Result<RuntimeParts> {
        bail!("the hardware adapters require Linux; use `run --sim`")
    }

    pub(super) fn cut_all(_hardware: &HardwareConfig) -> anyhow::Result<()> {
        bail!("the hardware adapters require Linux")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, String> {
        parse_args(args.iter().map(OsString::from)).map_err(|e| e.to_string())
    }

    #[test]
    fn subcommands_and_options() {
        assert_eq!(
            parse(&["run"]),
            Ok(Cli::Run {
                config: None,
                sim: false,
                banner: true
            })
        );
        assert_eq!(
            parse(&["run", "--sim", "--config", "a.toml"]),
            Ok(Cli::Run {
                config: Some("a.toml".into()),
                sim: true,
                banner: true
            })
        );
        assert_eq!(
            parse(&["run", "--no-banner"]),
            Ok(Cli::Run {
                config: None,
                sim: false,
                banner: false
            })
        );
        assert_eq!(
            parse(&["--config=b.toml", "stop"]),
            Ok(Cli::Stop {
                config: Some("b.toml".into())
            })
        );
        assert_eq!(
            parse(&["-c", "c.toml", "stop"]),
            Ok(Cli::Stop {
                config: Some("c.toml".into())
            })
        );
        assert_eq!(parse(&["run", "--help"]), Ok(Cli::Help));
        assert_eq!(parse(&["-V"]), Ok(Cli::Version));
        assert_eq!(
            parse(&["keygen"]),
            Ok(Cli::Keygen {
                output: None,
                force: false
            })
        );
        assert_eq!(
            parse(&["keygen", "-o", "k.key", "--force"]),
            Ok(Cli::Keygen {
                output: Some("k.key".into()),
                force: true
            })
        );
    }

    #[test]
    fn invalid_command_lines() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["fly"]).is_err());
        assert!(parse(&["run", "extra"]).is_err());
        assert!(parse(&["run", "--config"]).is_err());
        assert!(parse(&["run", "--speed"]).is_err());
        assert!(parse(&["stop", "--sim"]).is_err());
        assert!(parse(&["stop", "--no-banner"]).is_err());
        assert!(parse(&["run", "--output", "k.key"]).is_err());
        assert!(parse(&["keygen", "--force"]).is_err());
        assert!(parse(&["keygen", "--config", "a.toml"]).is_err());
    }

    #[test]
    fn sim_without_config_uses_the_loopback_defaults() {
        assert_eq!(load_config(None, true).unwrap(), Config::simulation());
    }

    #[cfg(not(feature = "sim"))]
    #[test]
    fn sim_is_refused_without_the_feature() {
        let error = run(None, true, true).unwrap_err();
        assert!(format!("{error:#}").contains("--features sim"), "{error:#}");
    }
}
