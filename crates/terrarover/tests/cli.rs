//! The real `terrarover` executable, run as a child process.
//!
//! The tests that start the simulation need the `sim` feature
//! (`cargo test --all --all-features`); the others run in every build.
//!
//! The child's stdout and stderr are pipes, never terminals: these tests
//! check the non-terminal form of the banner (one plain line or one log
//! message, no ASCII art, no escape sequence). The terminal form is covered
//! by the unit tests of `terrarover::banner`.

use std::path::PathBuf;
use std::process::{Command, Output};

const EXE: &str = env!("CARGO_BIN_EXE_terrarover");
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// A piece of the ASCII art (the wheels), absent from the non-terminal form.
const ART_PIECE: &str = "(O)---------(O)";

fn terrarover(args: &[&str]) -> Output {
    Command::new(EXE)
        .args(args)
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

/// Configuration file unique to this test process.
fn temp_config(name: &str, content: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "terrarover-test-{}-{name}.toml",
        std::process::id()
    ));
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn help_and_version() {
    let help = terrarover(&["--help"]);
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("terrarover run"));
    assert!(stdout.contains("--no-banner"));
    for args in [&["--version"][..], &["-V"]] {
        let version = terrarover(args);
        assert!(version.status.success());
        let stdout = String::from_utf8_lossy(&version.stdout);
        assert!(
            stdout.starts_with(&format!("terrarover {VERSION}")),
            "{stdout}"
        );
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
    }
}

#[test]
fn help_starts_with_a_one_line_banner_when_piped() {
    let help = terrarover(&["--help"]);
    let stdout = String::from_utf8_lossy(&help.stdout);
    let first = stdout.lines().next().unwrap();
    assert!(
        first.starts_with(&format!("TerraRover v{VERSION}")),
        "{stdout}"
    );
    assert!(!stdout.contains(ART_PIECE), "{stdout}");
    assert!(!stdout.contains('\x1b'), "{stdout}");
}

/// `run` without `[hardware]` fails after the announcement, on any host.
#[test]
fn run_logs_a_single_start_line_when_not_on_a_terminal() {
    let path = temp_config("banner", "[log]\nlevel = \"info\"\n");
    for extra in [&[][..], &["--no-banner"]] {
        let mut args = vec!["run", "--config", path.to_str().unwrap()];
        args.extend_from_slice(extra);
        let output = terrarover(&args);
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        let starting = format!("TerraRover v{VERSION}");
        assert_eq!(stderr.matches(&starting).count(), 1, "{stderr}");
        assert!(stderr.contains("starting (hardware)"), "{stderr}");
        assert!(!stderr.contains(ART_PIECE), "{stderr}");
        assert!(!stderr.contains('\x1b'), "{stderr}");
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn bad_command_line_exits_with_usage_error() {
    let output = terrarover(&["drive"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown subcommand"));
}

#[test]
fn stop_reports_a_missing_hardware_section_after_the_fallback_cut() {
    let path = temp_config("nohw", "[log]\nlevel = \"warn\"\n");
    let output = terrarover(&["stop", "--config", path.to_str().unwrap()]);
    std::fs::remove_file(&path).ok();
    // Exit in error whether the fallback cut-off succeeded (on a Pi) or not.
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[hardware]"), "{stderr}");
    assert!(stderr.contains("default"), "{stderr}");
    // `stop` (systemd) stays concise: no banner in any form.
    assert!(!stderr.contains("TerraRover"), "{stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn stop_still_tries_to_cut_with_an_invalid_configuration() {
    let path = temp_config("typo", "[rover.safety]\ncommand_timout = \"5s\"\n");
    let output = terrarover(&["stop", "--config", path.to_str().unwrap()]);
    std::fs::remove_file(&path).ok();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("command_timout"), "{stderr}");
    assert!(stderr.contains("default I²C bus"), "{stderr}");
}

#[test]
fn invalid_configuration_is_reported() {
    let path = temp_config("invalid", "[remote]\nmax_frame_rate = 0\n");
    // Validation happens before any adapter is built: no hardware needed.
    let output = terrarover(&["run", "--config", path.to_str().unwrap()]);
    std::fs::remove_file(&path).ok();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("max_frame_rate"));
}

#[cfg(not(feature = "sim"))]
#[test]
fn sim_without_the_feature_is_refused_clearly() {
    let output = terrarover(&["run", "--sim"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no simulation support"), "{stderr}");
    assert!(stderr.contains("--features sim"), "{stderr}");
}

/// Whole runtime in simulation, as a child process.
#[cfg(feature = "sim")]
mod simulation {
    use super::{EXE, temp_config};
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    const TIMEOUT: Duration = Duration::from_secs(10);

    /// Forwards the child's stderr lines to a channel (read with a timeout).
    fn stderr_lines(child: &mut Child) -> Receiver<String> {
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        rx
    }

    /// Waits for the first line containing `needle` and returns it.
    fn wait_for_line(lines: &Receiver<String>, needle: &str) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match lines.recv_timeout(left) {
                Ok(line) if line.contains(needle) => return line,
                Ok(_) => {}
                Err(error) => panic!("no log line containing {needle:?}: {error}"),
            }
        }
    }

    #[test]
    fn simulation_runs_until_sigterm_and_stops_cleanly() {
        let path = temp_config(
            "sim",
            "[remote]\ncommand_address = \"127.0.0.1:0\"\nvideo_address = \"127.0.0.1:0\"\n\
             [log]\nlevel = \"info\"\n",
        );
        let mut child = Command::new(EXE)
            .args(["run", "--sim", "--config", path.to_str().unwrap()])
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = stderr_lines(&mut child);
        // Not a terminal: one log message instead of the ASCII art.
        let starting = wait_for_line(&lines, "TerraRover v");
        assert!(starting.contains("starting (simulation)"), "{starting}");
        assert!(starting.contains(" INFO "), "{starting}");
        assert!(!starting.contains('\x1b'), "{starting}");
        wait_for_line(&lines, "runtime started");

        // SIGTERM, as sent by systemd (`kill` avoids any unsafe code here).
        let status = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        wait_for_line(&lines, "runtime stopped");

        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                child.kill().ok();
                panic!("terrarover did not exit after SIGTERM");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        std::fs::remove_file(&path).ok();
        assert!(status.success(), "exit status {status:?}");
    }
}
