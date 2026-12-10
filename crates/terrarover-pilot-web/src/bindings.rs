//! `wasm-bindgen` facade used by the pilot page (Facade pattern).
//!
//! The page sees three classes, `ControlLink`, `VideoLink` and `Reconnect`, with plain
//! numbers, strings and byte arrays; every protocol type stays in Rust.
//! Times are `performance.now()` values; updates come back as one JSON array
//! per [`ControlLink::take_updates`] call.
//!
//! ```mermaid
//! sequenceDiagram
//!     participant P as app.js
//!     participant L as ControlLink (WASM)
//!     participant W as WebSocket
//!     P->>L: new ControlLink(key, takeover, now)
//!     loop every call
//!         P->>L: receive(bytes, now) / poll(now) / drive(…) / stop()…
//!         P->>L: take_outgoing() until undefined
//!         L-->>P: Uint8Array
//!         P->>W: send(bytes)
//!         P->>L: take_updates()
//!         L-->>P: JSON array → display
//!     end
//! ```
//!
//! Out of the browser (native tests), these functions compile but must not
//! be called: `JsError` needs a JavaScript host.

use terrarover_trp::Psk;
use terrarover_trp::wire::Rgb;
use wasm_bindgen::prelude::*;

use crate::control::ControlPilot;
use crate::error::PilotError;
use crate::reconnect::{Ending, ReconnectPolicy};
use crate::time::Millis;
use crate::update::{mode_from_label, to_json};
use crate::video::VideoPilot;

/// Converts a client error into a JavaScript exception.
fn js_error(error: &PilotError) -> JsError {
    JsError::new(&error.to_string())
}

/// Narrows a JavaScript number to the `i16` of the wire types.
fn narrow(value: i32, what: &'static str) -> Result<i16, JsError> {
    i16::try_from(value).map_err(|_| js_error(&PilotError::InvalidValue(what)))
}

/// Parses the key typed in the page (base64, 32 bytes).
fn parse_psk(text: &str) -> Result<Psk, JsError> {
    Psk::from_base64(text).map_err(|error| js_error(&PilotError::Trp(error)))
}

/// Whether `text` is a valid pre-shared key (checked before storing it).
#[wasm_bindgen(js_name = isValidKey)]
#[must_use]
pub fn is_valid_key(text: &str) -> bool {
    Psk::from_base64(text).is_ok()
}

/// Control session, for the page (Facade pattern over [`ControlPilot`]).
#[wasm_bindgen]
#[derive(Debug)]
pub struct ControlLink(ControlPilot);

#[wasm_bindgen]
impl ControlLink {
    /// Starts a session; drain [`ControlLink::take_outgoing`] once the
    /// WebSocket is open.
    ///
    /// # Errors
    /// Invalid key, or no random source.
    #[wasm_bindgen(constructor)]
    pub fn new(key: &str, takeover: bool, now_ms: f64) -> Result<Self, JsError> {
        ControlPilot::new(&parse_psk(key)?, takeover, Millis::from_js(now_ms))
            .map(Self)
            .map_err(|error| js_error(&error))
    }

    /// Whether the session is open.
    #[wasm_bindgen(getter, js_name = isOpen)]
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.0.is_open()
    }

    /// Whether the session has ended (close the WebSocket).
    #[wasm_bindgen(getter, js_name = isClosed)]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Reads one binary WebSocket message.
    pub fn receive(&mut self, bytes: &[u8], now_ms: f64) {
        self.0.receive(bytes, Millis::from_js(now_ms));
    }

    /// Advances the timers (every 20 ms).
    pub fn poll(&mut self, now_ms: f64) {
        self.0.poll(Millis::from_js(now_ms));
    }

    /// Current drive order, thousandths (`-1000..=1000`).
    ///
    /// # Errors
    /// Out-of-range value.
    pub fn drive(&mut self, throttle: i32, turn: i32, now_ms: f64) -> Result<(), JsError> {
        let throttle = narrow(throttle, "throttle out of range")?;
        let turn = narrow(turn, "turn out of range")?;
        self.0
            .drive(throttle, turn, Millis::from_js(now_ms))
            .map_err(|error| js_error(&error))
    }

    /// `Stop`; returns its frame number.
    ///
    /// # Errors
    /// Session not open.
    pub fn stop(&mut self) -> Result<u32, JsError> {
        self.0.stop().map_err(|error| js_error(&error))
    }

    /// Emergency stop; returns its frame number.
    ///
    /// # Errors
    /// Session not open.
    #[wasm_bindgen(js_name = emergencyStop)]
    pub fn emergency_stop(&mut self) -> Result<u32, JsError> {
        self.0.emergency_stop().map_err(|error| js_error(&error))
    }

    /// `Resume`; returns its frame number.
    ///
    /// # Errors
    /// Session not open.
    pub fn resume(&mut self) -> Result<u32, JsError> {
        self.0.resume().map_err(|error| js_error(&error))
    }

    /// Switches mode (`"manual"`, `"obstacle-avoidance"`,
    /// `"line-following"`, `"light-following"`).
    ///
    /// # Errors
    /// Unknown mode, or session not open.
    #[wasm_bindgen(js_name = setMode)]
    pub fn set_mode(&mut self, mode: &str) -> Result<u32, JsError> {
        let mode =
            mode_from_label(mode).ok_or_else(|| js_error(&PilotError::InvalidValue("mode")))?;
        self.0.set_mode(mode).map_err(|error| js_error(&error))
    }

    /// Orients the head (degrees, `-90..=90`).
    ///
    /// # Errors
    /// Out-of-range angle, or session not open.
    #[wasm_bindgen(js_name = pointHead)]
    pub fn point_head(&mut self, pan: i32, tilt: i32) -> Result<u32, JsError> {
        let pan = narrow(pan, "head angle out of range")?;
        let tilt = narrow(tilt, "head angle out of range")?;
        self.0
            .point_head(pan, tilt)
            .map_err(|error| js_error(&error))
    }

    /// Buzzer on or off.
    ///
    /// # Errors
    /// Session not open.
    #[wasm_bindgen(js_name = setBuzzer)]
    pub fn set_buzzer(&mut self, on: bool) -> Result<u32, JsError> {
        self.0.set_buzzer(on).map_err(|error| js_error(&error))
    }

    /// Every LED to one color.
    ///
    /// # Errors
    /// Session not open.
    #[wasm_bindgen(js_name = setLeds)]
    pub fn set_leds(&mut self, red: u8, green: u8, blue: u8) -> Result<u32, JsError> {
        self.0
            .set_leds(Rgb { red, green, blue })
            .map_err(|error| js_error(&error))
    }

    /// Orderly end (`Goodbye`).
    pub fn goodbye(&mut self) {
        self.0.goodbye();
    }

    /// Next message to send, or `undefined`.
    #[wasm_bindgen(js_name = takeOutgoing)]
    pub fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        self.0.take_outgoing()
    }

    /// Updates since the last call, as a JSON array.
    #[wasm_bindgen(js_name = takeUpdates)]
    pub fn take_updates(&mut self) -> String {
        to_json(&self.0.take_updates())
    }
}

/// Video session, for the page (Facade pattern over [`VideoPilot`]).
#[wasm_bindgen]
#[derive(Debug)]
pub struct VideoLink(VideoPilot);

#[wasm_bindgen]
impl VideoLink {
    /// Starts a video session.
    ///
    /// # Errors
    /// Invalid key, or no random source.
    #[wasm_bindgen(constructor)]
    pub fn new(key: &str, takeover: bool, now_ms: f64) -> Result<Self, JsError> {
        VideoPilot::new(&parse_psk(key)?, takeover, Millis::from_js(now_ms))
            .map(Self)
            .map_err(|error| js_error(&error))
    }

    /// Whether the session is open.
    #[wasm_bindgen(getter, js_name = isOpen)]
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.0.is_open()
    }

    /// Whether the session has ended.
    #[wasm_bindgen(getter, js_name = isClosed)]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Reads one binary WebSocket message.
    pub fn receive(&mut self, bytes: &[u8], now_ms: f64) {
        self.0.receive(bytes, Millis::from_js(now_ms));
    }

    /// Advances the timers.
    pub fn poll(&mut self, now_ms: f64) {
        self.0.poll(Millis::from_js(now_ms));
    }

    /// Orderly end.
    pub fn goodbye(&mut self) {
        self.0.goodbye();
    }

    /// Latest complete JPEG image, or `undefined`.
    #[wasm_bindgen(js_name = takeImage)]
    pub fn take_image(&mut self) -> Option<Vec<u8>> {
        self.0.take_image()
    }

    /// Next message to send, or `undefined`.
    #[wasm_bindgen(js_name = takeOutgoing)]
    pub fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        self.0.take_outgoing()
    }

    /// Updates since the last call, as a JSON array.
    #[wasm_bindgen(js_name = takeUpdates)]
    pub fn take_updates(&mut self) -> String {
        to_json(&self.0.take_updates())
    }
}

/// Reconnection policy, for the page (Facade pattern over
/// [`ReconnectPolicy`]).
#[wasm_bindgen]
#[derive(Debug, Default)]
pub struct Reconnect(ReconnectPolicy);

#[wasm_bindgen]
impl Reconnect {
    /// Policy for a new key.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Self {
        Self(ReconnectPolicy::new())
    }

    /// The control session opened (`link_timeout_ms` of its `Welcome`).
    pub fn opened(&mut self, link_timeout_ms: u32) {
        self.0
            .opened(std::time::Duration::from_millis(link_timeout_ms.into()));
    }

    /// The control session ended: `reason` is a goodbye label, `"local"`, or
    /// anything else for a loss. Returns the next action as JSON
    /// (`{"action": "retry", "delay_ms": 1000}`, `{"action": "ask-key"}`…).
    pub fn ended(&mut self, reason: &str, ever_open: bool, now_ms: f64) -> String {
        let next = self.0.ended(
            Ending::from_label(reason),
            ever_open,
            Millis::from_js(now_ms),
        );
        // Cannot fail (a tag and an integer); the fallback keeps the page
        // on the safe side (no automatic retry).
        serde_json::to_string(&next).unwrap_or_else(|_| "{\"action\":\"stay\"}".to_owned())
    }

    /// Whether a connection made now should ask for a takeover.
    #[must_use]
    pub fn takeover(&self, now_ms: f64) -> bool {
        self.0.takeover(Millis::from_js(now_ms))
    }
}
