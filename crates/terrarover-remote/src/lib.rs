//! Network adapters of TerraRover.
//!
//! This crate is a driving **and** driven adapter of the hexagonal
//! architecture (ADR 0001, ADR 0009): it turns network messages into
//! [`Command`](terrarover_core::Command)s for the control thread and turns
//! [`RoverEvent`](terrarover_core::RoverEvent)s back into network messages.
//! The core never sees any socket or text format.
//!
//! The only protocol implemented so far is the one of the Freenove client
//! shipped with the kit ([`freenove`]):
//!
//! | Module | Content |
//! |---|---|
//! | [`freenove::protocol`] | Pure parsing and encoding of the `CMD_*` text lines, unit conversions, bounded line splitter |
//! | [`freenove::command_server`] | [`FreenoveRemoteServer`]: TCP command server (port 5000) |
//! | [`freenove::video_server`] | [`VideoServer`]: length-prefixed JPEG stream (port 8000) |
//! | [`arbiter`] | [`RemoteArbiter`]: Freenove suspended while a TRP session holds a [`TrpLease`] (ADR 0015 § 7) |
//! | [`camera`] | [`SharedCamera`]: camera shared by the video servers, [`CameraUse`] (ADR 0015 § 8) |
//! | [`net`] | [`net::DeadlineStream`]: socket whose reads and writes all end by an overall deadline (slowloris) |
//! | [`trp`] | [`trp::TrpControlServer`], [`trp::TrpVideoServer`]: TRP sessions handed over by the web server (ADR 0015 § 4 to § 8) |
//! | [`web`] | [`WebServer`]: HTTPS pilot page and WebSocket upgrade, Noise handshake, handoff of authenticated TRP sessions (ADR 0015 § 1, § 2, § 9) |
//!
//! Every server runs on its own thread with blocking sockets and short
//! timeouts (ADR 0003): it never blocks the control loop (bounded channels,
//! `try_send`) and always notices a stop request within one poll interval.
//! The protocol itself is documented in `docs/protocole-freenove.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod arbiter;
pub mod camera;
pub mod freenove;
pub mod net;
pub mod trp;
pub mod web;

pub use arbiter::{Pilot, RemoteArbiter, TrpLease};
pub use camera::{CameraUse, SharedCamera};
pub use freenove::{FreenoveRemoteServer, RemoteError, ServerHandle, VideoServer};
pub use web::WebServer;
