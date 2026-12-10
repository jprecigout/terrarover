//! Composition root of TerraRover (ADR 0002).
//!
//! The `terrarover` binary reads the configuration, builds the adapters
//! (Linux hardware, or simulation with `--sim`), wires them to the
//! [`Rover`](terrarover_core::Rover) and runs the threads of
//! `docs/architecture.md` § 10. This library part holds everything except
//! the command line, so that the integration tests (`tests/`) can run the
//! whole runtime in simulation.
//!
//! | Module | Content |
//! |---|---|
//! | [`banner`] | Start-up banner, version line, colour/terminal rules ([`banner::Presentation`]) |
//! | [`config`] | TOML configuration file ([`config::Config`]) |
//! | [`runtime`] | Threads, channels, [`runtime::Supervisor`], [`runtime::SignalHandler`], ordered shutdown |
//! | [`secrets`] | TRP key file and TLS private key: permission check, generation (`keygen`) |
//! | [`pilot_site`] | Browser pilot page embedded at build time (`build.rs`, ADR 0015 step 7) |
//! | [`observers`] | [`observers::LogObserver`], [`observers::ChannelObserver`] (one per network adapter, with its [`observers::EventFilter`]) |
//! | `sim` | Simulated composition and real-time clock pump (feature `sim`) |
//!
//! `anyhow` is used here and only here (`CLAUDE.md`): errors are reported to
//! the operator, never matched on.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod banner;
pub mod config;
pub mod observers;
pub mod pilot_site;
pub mod runtime;
pub mod secrets;
#[cfg(feature = "sim")]
pub mod sim;
