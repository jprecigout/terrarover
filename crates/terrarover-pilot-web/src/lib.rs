//! Browser pilot client of TerraRover (ADR 0015 § 1, step 7 of its plan).
//!
//! The pilot page (`www/`: HTML, CSS, JavaScript) owns everything the
//! browser provides: WebSockets, timers, keyboard, gamepad, touch, canvas.
//! This crate owns the protocol: it runs the TRP sessions of
//! `terrarover-trp` (the very code of the rover side) and the client rules of
//! ADR 0015 § 5 (heartbeat, drive repetition, link watchdog), so that the
//! JavaScript never sees a key, a nonce or a frame number.
//!
//! | Module | Content |
//! |---|---|
//! | [`time`] | [`Millis`]: the page clock (`performance.now()`) |
//! | [`connection`] | [`Connection`]: one TRP session, from handshake to close (State pattern) |
//! | [`heartbeat`] | [`Heartbeat`]: `Ping` schedule and link watchdog of an open session |
//! | [`control`] | [`ControlPilot`]: control session (orders, drive stream, acknowledgements) |
//! | [`video`] | [`VideoPilot`]: video session (image reassembly) |
//! | [`reconnect`] | [`ReconnectPolicy`]: retry, ask for the key, or leave another pilot alone |
//! | [`update`] | [`Update`]: what the page displays, serialized as JSON |
//! | [`bindings`] | `wasm-bindgen` facade used by the page (`ControlLink`, `VideoLink`, `Reconnect`) |
//!
//! Every type except [`bindings`] is plain Rust, without any browser API:
//! the session logic is tested natively (`cargo test`). Time is always given
//! by the caller, never read here.
//!
//! The JavaScript side follows one loop: call a method, then drain
//! [`ControlPilot::take_outgoing`] into the WebSocket and
//! [`ControlPilot::take_updates`] into the page.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod bindings;
pub mod connection;
pub mod control;
mod error;
pub mod heartbeat;
pub mod reconnect;
pub mod time;
pub mod update;
pub mod video;

pub use connection::Connection;
pub use control::ControlPilot;
pub use error::PilotError;
pub use heartbeat::Heartbeat;
pub use reconnect::ReconnectPolicy;
pub use time::Millis;
pub use update::Update;
pub use video::VideoPilot;
