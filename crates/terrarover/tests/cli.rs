//! The real `terrarover` executable, run as a child process.
//!
//! The tests that start the simulation need the `sim` feature
//! (`cargo test --all --all-features`); the others run in every build.

use std::path::PathBuf;
use std::process::{Command, Output};

const EXE: &str = env!("CARGO_BIN_EXE_terrarover");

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
    assert!(String::from_utf8_lossy(&help.stdout).contains("terrarover run"));
    let version = terrarover(&["--version"]);
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("terrarover "));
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

    fn wait_for_line(lines: &Receiver<String>, needle: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match lines.recv_timeout(left) {
                Ok(line) if line.contains(needle) => return,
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
