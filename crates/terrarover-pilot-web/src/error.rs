//! Error type of the browser client.

use terrarover_trp::TrpError;

/// Why a client operation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PilotError {
    /// Protocol failure (wrong key, broken session…): the session is closed.
    #[error(transparent)]
    Trp(#[from] TrpError),
    /// An order was given while the session is not open; nothing was sent.
    #[error("the session is not open")]
    NotOpen,
    /// A value given by the page is out of range; nothing was sent.
    #[error("invalid value: {0}")]
    InvalidValue(&'static str),
}
