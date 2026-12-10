//! One TRP session of the browser, from handshake to close.
//!
//! State pattern over the typestates of `terrarover_trp::session`: the page
//! keeps one long-lived object per WebSocket, so the consuming steps
//! ([`ClientHandshake`] → [`ClientAwaitingWelcome`] → [`ClientSession`]) are
//! held in a private `Phase` enum that each received message moves forward.
//!
//! ```mermaid
//! stateDiagram-v2
//!     [*] --> Handshake : start (message 1 queued)
//!     Handshake --> AwaitingWelcome : message 2 (Hello queued)
//!     AwaitingWelcome --> Open : Welcome
//!     AwaitingWelcome --> Closed : Goodbye (busy, version) or error
//!     Open --> Closed : Goodbye, error or close()
//!     Handshake --> Closed : error (wrong key)
//! ```
//!
//! Any error is fatal (ADR 0015 § 4): the connection moves to `Closed` and
//! the page closes the WebSocket.

use std::collections::VecDeque;

use terrarover_trp::session::{ClientAwaitingWelcome, ClientHandshake, ClientSession};
use terrarover_trp::wire::{Channel, GoodbyeReason, Hello, Welcome};
use terrarover_trp::{ClientMessage, Frame, Psk, ServerMessage, TrpError, VersionRange};

use crate::error::PilotError;

/// Step of the session.
#[derive(Debug)]
enum Phase {
    /// Message 1 sent, waiting for message 2 of the rover. Boxed: the
    /// handshake state is several times larger than the other steps, and the
    /// connection lives in the phase it is in for most of its life.
    Handshake(Box<ClientHandshake>),
    /// `Hello` sent, waiting for `Welcome`.
    AwaitingWelcome(ClientAwaitingWelcome),
    /// Session open.
    Open(ClientSession),
    /// Ended (or failed): nothing more is read or sent.
    Closed,
}

/// What one received message produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// Handshake answer read; the `Hello` is queued for sending.
    HelloQueued,
    /// The rover accepted the session.
    Opened(Welcome),
    /// A message of the open session.
    Message(ServerMessage),
    /// The rover refused or ended the session.
    Closed(GoodbyeReason),
}

/// One TRP session seen from the browser (State pattern, see the module
/// documentation).
///
/// Outgoing WebSocket messages are queued: the caller drains them with
/// [`Connection::take_outgoing`] after every call.
#[derive(Debug)]
pub struct Connection {
    phase: Phase,
    hello: Hello,
    outbox: VecDeque<Vec<u8>>,
}

impl Connection {
    /// Starts a session on `channel` and queues the first handshake message.
    ///
    /// `takeover` replaces a session of the same channel already open on the
    /// rover instead of being refused as busy (ADR 0015 § 7).
    ///
    /// # Errors
    /// [`TrpError::Noise`] if the handshake cannot be built (no random
    /// source).
    pub fn start(psk: &Psk, channel: Channel, takeover: bool) -> Result<Self, TrpError> {
        let (handshake, first) = ClientHandshake::start(psk)?;
        Ok(Self {
            phase: Phase::Handshake(Box::new(handshake)),
            hello: Hello {
                versions: VersionRange::CURRENT,
                channel,
                takeover,
            },
            outbox: VecDeque::from([first]),
        })
    }

    /// Whether the session is open (`Welcome` received, not closed).
    #[must_use]
    pub const fn is_open(&self) -> bool {
        matches!(self.phase, Phase::Open(_))
    }

    /// Whether the session has ended.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        matches!(self.phase, Phase::Closed)
    }

    /// Reads one WebSocket binary message from the rover.
    ///
    /// # Errors
    /// Any protocol error ([`PilotError::Trp`]: wrong key, altered frame,
    /// unexpected message…), or [`PilotError::NotOpen`] once closed; the
    /// connection is then closed for good.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Received, PilotError> {
        // The phase is moved out (typestates are consumed) and only put back
        // on success: an error leaves `Closed` behind.
        let phase = std::mem::replace(&mut self.phase, Phase::Closed);
        match phase {
            Phase::Handshake(handshake) => {
                let (awaiting, hello) = handshake.finish(bytes, self.hello)?;
                self.outbox.push_back(hello);
                self.phase = Phase::AwaitingWelcome(awaiting);
                Ok(Received::HelloQueued)
            }
            Phase::AwaitingWelcome(awaiting) => match awaiting.receive(bytes) {
                Ok((session, welcome)) => {
                    self.phase = Phase::Open(session);
                    Ok(Received::Opened(welcome))
                }
                Err(TrpError::Closed(reason)) => Ok(Received::Closed(reason)),
                Err(error) => Err(error.into()),
            },
            Phase::Open(mut session) => {
                let Frame { message, .. } = session.receive(bytes)?;
                if let ServerMessage::Goodbye(reason) = message {
                    return Ok(Received::Closed(reason));
                }
                self.phase = Phase::Open(session);
                Ok(Received::Message(message))
            }
            Phase::Closed => Err(PilotError::NotOpen),
        }
    }

    /// Queues a message of the open session; returns its frame number (the
    /// `seq` echoed by `Ack` and `Outcome`).
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before `Welcome` or after the close (nothing
    /// queued); [`PilotError::Trp`] if encryption fails, which closes the
    /// connection.
    pub fn send(&mut self, message: ClientMessage) -> Result<u32, PilotError> {
        let Phase::Open(session) = &mut self.phase else {
            return Err(PilotError::NotOpen);
        };
        match session.send(message) {
            Ok((seq, bytes)) => {
                self.outbox.push_back(bytes);
                Ok(seq)
            }
            Err(error) => {
                self.phase = Phase::Closed;
                Err(error.into())
            }
        }
    }

    /// Ends the session: queues `Goodbye` if it is open, then closes.
    pub fn close(&mut self) {
        // Best effort: if the goodbye cannot be encrypted, the WebSocket
        // close tells the rover anyway (it then sees a lost link).
        let _ = self.send(ClientMessage::Goodbye);
        self.phase = Phase::Closed;
    }

    /// Ends the session without a word: the link is dead (or broken), so a
    /// `Goodbye` would not arrive anyway. Messages not yet taken are dropped.
    pub fn abort(&mut self) {
        self.phase = Phase::Closed;
        self.outbox.clear();
    }

    /// Next WebSocket binary message to send, oldest first.
    pub fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        self.outbox.pop_front()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use terrarover_trp::session::{Authenticated, Negotiation, ServerHandshake, ServerSession};
    use terrarover_trp::wire::Timing;

    use super::*;

    /// The rover side of a test session, driven by hand.
    pub(crate) struct FakeRover {
        pub(crate) session: ServerSession,
    }

    pub(crate) fn psk() -> Psk {
        Psk::from_bytes([7; 32])
    }

    /// Runs the handshake up to the authenticated rover.
    pub(crate) fn authenticate(client: &mut Connection, key: &Psk) -> Authenticated {
        let first = client.take_outgoing().unwrap();
        let (server, answer) = ServerHandshake::new(key).unwrap().respond(&first).unwrap();
        assert_eq!(client.receive(&answer).unwrap(), Received::HelloQueued);
        let hello = client.take_outgoing().unwrap();
        let Negotiation::Agreed(auth) =
            server.receive_hello(&hello, VersionRange::CURRENT).unwrap()
        else {
            panic!("refused");
        };
        auth
    }

    /// Opens a session on `channel`; returns both ends.
    pub(crate) fn open(channel: Channel, timing: Timing) -> (Connection, FakeRover) {
        let mut client = Connection::start(&psk(), channel, false).unwrap();
        let auth = authenticate(&mut client, &psk());
        assert_eq!(auth.hello().channel, channel);
        let (session, welcome) = auth.welcome(timing).unwrap();
        assert!(matches!(
            client.receive(&welcome).unwrap(),
            Received::Opened(Welcome { version: 1, .. })
        ));
        (client, FakeRover { session })
    }

    #[test]
    fn opens_and_exchanges_messages() {
        let (mut client, mut rover) = open(Channel::Control, Timing::default());
        assert!(client.is_open());
        let seq = client.send(ClientMessage::Stop).unwrap();
        // Hello was frame 1.
        assert_eq!(seq, 2);
        let frame = rover
            .session
            .receive(&client.take_outgoing().unwrap())
            .unwrap();
        assert_eq!(frame.message, ClientMessage::Stop);

        let (_, pong) = rover
            .session
            .send(ServerMessage::Pong {
                client_ms: 1,
                state: terrarover_trp::wire::State::Idle,
            })
            .unwrap();
        assert!(matches!(
            client.receive(&pong).unwrap(),
            Received::Message(ServerMessage::Pong { client_ms: 1, .. })
        ));
    }

    #[test]
    fn nothing_is_sent_before_welcome() {
        let mut client = Connection::start(&psk(), Channel::Control, false).unwrap();
        assert!(matches!(
            client.send(ClientMessage::Stop),
            Err(PilotError::NotOpen)
        ));
        // Only the first handshake message is queued.
        assert!(client.take_outgoing().is_some());
        assert!(client.take_outgoing().is_none());
    }

    #[test]
    fn wrong_key_closes_the_connection() {
        let mut client = Connection::start(&psk(), Channel::Control, false).unwrap();
        let first = client.take_outgoing().unwrap();
        // A rover with another key cannot even read message 1; a rover
        // answering with another key is refused by the client.
        let other = Psk::from_bytes([8; 32]);
        assert!(
            ServerHandshake::new(&other)
                .unwrap()
                .respond(&first)
                .is_err()
        );
        let mut probe = Connection::start(&other, Channel::Control, false).unwrap();
        let (_, answer) = ServerHandshake::new(&other)
            .unwrap()
            .respond(&probe.take_outgoing().unwrap())
            .unwrap();
        assert!(matches!(client.receive(&answer), Err(PilotError::Trp(_))));
        assert!(client.is_closed());
        assert!(matches!(client.receive(&answer), Err(PilotError::NotOpen)));
    }

    #[test]
    fn busy_rover_is_reported_as_closed() {
        let mut client = Connection::start(&psk(), Channel::Video, false).unwrap();
        let auth = authenticate(&mut client, &psk());
        let goodbye = auth.refuse(GoodbyeReason::Busy).unwrap();
        assert_eq!(
            client.receive(&goodbye).unwrap(),
            Received::Closed(GoodbyeReason::Busy)
        );
        assert!(client.is_closed());
    }

    #[test]
    fn goodbye_of_the_rover_closes_and_close_sends_goodbye() {
        let (mut client, mut rover) = open(Channel::Control, Timing::default());
        let (_, bye) = rover
            .session
            .send(ServerMessage::Goodbye(GoodbyeReason::Replaced))
            .unwrap();
        assert_eq!(
            client.receive(&bye).unwrap(),
            Received::Closed(GoodbyeReason::Replaced)
        );
        assert!(client.is_closed());

        let (mut client, mut rover) = open(Channel::Control, Timing::default());
        client.close();
        assert!(client.is_closed());
        let frame = rover
            .session
            .receive(&client.take_outgoing().unwrap())
            .unwrap();
        assert_eq!(frame.message, ClientMessage::Goodbye);
    }

    #[test]
    fn altered_frame_closes_the_connection() {
        let (mut client, mut rover) = open(Channel::Control, Timing::default());
        let (_, mut pong) = rover
            .session
            .send(ServerMessage::Pong {
                client_ms: 1,
                state: terrarover_trp::wire::State::Idle,
            })
            .unwrap();
        pong[0] ^= 1;
        assert!(client.receive(&pong).is_err());
        assert!(client.is_closed());
    }
}
