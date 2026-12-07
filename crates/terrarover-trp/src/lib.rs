//! TerraRover Protocol (TRP), without any I/O (ADR 0015).
//!
//! This crate holds everything the rover and the browser client must agree
//! on, so that both sides compile the very same code (the browser through
//! WebAssembly):
//!
//! | Module | Content |
//! |---|---|
//! | [`wire`] | Wire types (messages, validated values), distinct from the core types |
//! | [`codec`] | `postcard` encoding of a [`wire::Frame`], strict decoding |
//! | [`crypto`] | Pre-shared key ([`Psk`]) and Noise `NNpsk0` primitives |
//! | [`session`] | Session state machine (typestate): handshake, version negotiation, established session |
//! | [`video`] | Splitting a JPEG image into chunks and reassembling it |
//!
//! Nothing here opens a socket, reads a clock or spawns a thread: callers feed
//! bytes in and send the bytes they get back (the transport, WebSocket over
//! TLS, belongs to `terrarover-remote` and to the browser). Conversions to and
//! from the core types (`Command`, `RoverEvent`) belong to the rover adapter
//! (`terrarover-remote::trp`), so that this crate does not depend on the core.
//!
//! WebAssembly: the crate compiles for `wasm32-unknown-unknown`, provided the
//! final browser crate enables the `wasm_js` feature of `getrandom` (source
//! of the Noise ephemeral keys, `crypto.getRandomValues`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod codec;
pub mod crypto;
mod error;
pub mod session;
pub mod video;
pub mod wire;

pub use crypto::Psk;
pub use error::TrpError;
pub use wire::{ClientMessage, Frame, PROTOCOL_VERSION, ServerMessage, VersionRange};
/// Re-exported: [`Psk::to_base64`] returns a `zeroize::Zeroizing`, so callers
/// use the same version of the crate.
pub use zeroize;
