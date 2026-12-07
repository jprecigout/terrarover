//! Session state machine of TRP, without I/O (ADR 0015 § 3 and § 4).
//!
//! Typestate pattern: each step of a session is its own type, and a step can
//! only be reached by consuming the previous one, so that the compiler forbids
//! sending a command before the handshake or reading a `Hello` twice.
//!
//! ```mermaid
//! stateDiagram-v2
//!     [*] --> ServerHandshake
//!     ServerHandshake --> ServerAwaitingHello : respond(message 1)
//!     ServerAwaitingHello --> Authenticated : receive_hello (common version)
//!     ServerAwaitingHello --> [*] : no common version (Goodbye)
//!     Authenticated --> ServerSession : welcome
//!     Authenticated --> [*] : refuse (Busy)
//! ```
//!
//! The client mirrors it: [`ClientHandshake`] → [`ClientAwaitingWelcome`] →
//! [`ClientSession`].
//!
//! Every method takes the bytes received and returns the bytes to send: the
//! caller owns the transport (one WebSocket binary message per call). Any
//! error is fatal: the caller closes the transport.

use std::marker::PhantomData;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::codec;
use crate::crypto::{self, Psk, Role, Transport};
use crate::error::TrpError;
use crate::wire::{
    Channel, ClientMessage, Frame, GoodbyeReason, Hello, ServerMessage, Timing, VersionRange,
    Welcome,
};

/// Compile-time proof that the rover-side states can move between threads:
/// the handshake runs on `remote-web` and the established session is handed
/// to the session thread (ADR 0015 § 9). A non-`Send` field (or a `snow`
/// upgrade) breaks the build here instead of in the server.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<ServerHandshake>();
    assert_send::<ServerAwaitingHello>();
    assert_send::<Authenticated>();
    assert_send::<ServerSession>();
};

/// Encrypted, numbered link shared by every step after the handshake.
#[derive(Debug)]
struct Link {
    transport: Transport,
    /// Number of the next frame we send (frames are numbered from 1).
    next_out: u32,
    /// Number of the last frame received (0: none yet).
    last_in: u32,
}

impl Link {
    fn new(state: snow::HandshakeState) -> Result<Self, TrpError> {
        Ok(Self {
            transport: Transport::new(state)?,
            next_out: 1,
            last_in: 0,
        })
    }

    /// Numbers, encodes and encrypts a message; returns its number.
    fn seal<M: Serialize>(&mut self, message: M) -> Result<(u32, Vec<u8>), TrpError> {
        let seq = self.next_out;
        // Checked before encrypting, so that no Noise nonce is spent on a
        // frame that could not be numbered.
        let following = seq.checked_add(1).ok_or(TrpError::SequenceExhausted)?;
        let plaintext = codec::encode(&Frame { seq, message })?;
        let ciphertext = self.transport.encrypt(&plaintext)?;
        self.next_out = following;
        Ok((seq, ciphertext))
    }

    /// Decrypts, decodes and checks the numbering of a frame.
    fn open<M: DeserializeOwned>(&mut self, ciphertext: &[u8]) -> Result<Frame<M>, TrpError> {
        let plaintext = self.transport.decrypt(ciphertext)?;
        let frame: Frame<M> = codec::decode(&plaintext)?;
        // Noise already guarantees order and completeness, so frames must be
        // numbered 1, 2, 3… exactly; anything else is a buggy or hostile
        // peer, not a network accident.
        if Some(frame.seq) != self.last_in.checked_add(1) {
            return Err(TrpError::SequenceOutOfOrder {
                previous: self.last_in,
                got: frame.seq,
            });
        }
        self.last_in = frame.seq;
        Ok(frame)
    }
}

/// Rover side, step 1: waits for the first handshake message.
#[derive(Debug)]
pub struct ServerHandshake {
    state: snow::HandshakeState,
}

impl ServerHandshake {
    /// Prepares a handshake with the pre-shared key.
    ///
    /// # Errors
    /// [`TrpError::Noise`] if `snow` cannot build the state.
    pub fn new(psk: &Psk) -> Result<Self, TrpError> {
        Ok(Self {
            state: crypto::handshake(psk, Role::Responder)?,
        })
    }

    /// Reads the client message `-> psk, e` and returns the answer
    /// `<- e, ee` to send.
    ///
    /// Success does **not** authenticate the client: this message can be a
    /// replay. Only [`ServerAwaitingHello::receive_hello`] does.
    ///
    /// # Errors
    /// [`TrpError::Noise`] on a malformed message.
    pub fn respond(mut self, message: &[u8]) -> Result<(ServerAwaitingHello, Vec<u8>), TrpError> {
        crypto::read_handshake(&mut self.state, message)?;
        let answer = crypto::write_handshake(&mut self.state)?;
        Ok((
            ServerAwaitingHello {
                link: Link::new(self.state)?,
            },
            answer,
        ))
    }
}

/// Rover side, step 2: waits for the client [`Hello`].
#[derive(Debug)]
pub struct ServerAwaitingHello {
    link: Link,
}

/// Result of [`ServerAwaitingHello::receive_hello`].
#[derive(Debug)]
pub enum Negotiation {
    /// The client holds the key and shares a version with the rover.
    Agreed(Authenticated),
    /// The client holds the key but shares no version: send `goodbye`, then
    /// close.
    Refused {
        /// Encrypted [`ServerMessage::Goodbye`] (`UnsupportedVersion`).
        goodbye: Vec<u8>,
    },
}

impl ServerAwaitingHello {
    /// Decrypts the first transport message, which must be a [`Hello`]. A
    /// successful decryption proves that the client holds the pre-shared key:
    /// the session is **authenticated** from here (ADR 0015 § 2).
    ///
    /// # Errors
    /// [`TrpError::Noise`] if the client does not hold the key (or the message
    /// was altered), [`TrpError::Decode`] or [`TrpError::UnexpectedMessage`]
    /// if it is not a `Hello`.
    pub fn receive_hello(
        mut self,
        message: &[u8],
        supported: VersionRange,
    ) -> Result<Negotiation, TrpError> {
        let frame: Frame<ClientMessage> = self.link.open(message)?;
        let ClientMessage::Hello(hello) = frame.message else {
            return Err(TrpError::UnexpectedMessage("first message is not Hello"));
        };
        match supported.negotiate(hello.versions) {
            Some(version) => Ok(Negotiation::Agreed(Authenticated {
                link: self.link,
                hello,
                version,
            })),
            None => {
                let (_, goodbye) = self
                    .link
                    .seal(ServerMessage::Goodbye(GoodbyeReason::UnsupportedVersion))?;
                Ok(Negotiation::Refused { goodbye })
            }
        }
    }
}

/// Rover side, step 3: authenticated client, version agreed; the caller
/// decides whether the session may open (one session per channel,
/// `takeover`, ADR 0015 § 7).
#[derive(Debug)]
pub struct Authenticated {
    link: Link,
    hello: Hello,
    version: u16,
}

impl Authenticated {
    /// The client `Hello` (channel, takeover).
    #[must_use]
    pub const fn hello(&self) -> Hello {
        self.hello
    }

    /// Negotiated version.
    #[must_use]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Opens the session; returns the encrypted [`Welcome`] to send.
    ///
    /// # Errors
    /// [`TrpError::Noise`] on an encryption failure.
    pub fn welcome(mut self, timing: Timing) -> Result<(ServerSession, Vec<u8>), TrpError> {
        let welcome = Welcome {
            version: self.version,
            timing,
        };
        let (_, bytes) = self.link.seal(ServerMessage::Welcome(welcome))?;
        Ok((
            Session::new(self.link, self.version, self.hello.channel),
            bytes,
        ))
    }

    /// Refuses the session (e.g. [`GoodbyeReason::Busy`]); returns the
    /// encrypted goodbye to send before closing.
    ///
    /// # Errors
    /// [`TrpError::Noise`] on an encryption failure.
    pub fn refuse(mut self, reason: GoodbyeReason) -> Result<Vec<u8>, TrpError> {
        Ok(self.link.seal(ServerMessage::Goodbye(reason))?.1)
    }
}

/// Browser side, step 1: first handshake message sent, waits for the answer.
#[derive(Debug)]
pub struct ClientHandshake {
    state: snow::HandshakeState,
}

impl ClientHandshake {
    /// Starts a handshake; returns the first message `-> psk, e` to send.
    ///
    /// # Errors
    /// [`TrpError::Noise`] if `snow` cannot build the state or draw the
    /// ephemeral key.
    pub fn start(psk: &Psk) -> Result<(Self, Vec<u8>), TrpError> {
        let mut state = crypto::handshake(psk, Role::Initiator)?;
        let message = crypto::write_handshake(&mut state)?;
        Ok((Self { state }, message))
    }

    /// Reads the answer `<- e, ee` and sends `hello`, the first transport
    /// message; returns it.
    ///
    /// # Errors
    /// [`TrpError::Noise`] if the rover does not hold the same key (the
    /// answer cannot be read).
    pub fn finish(
        mut self,
        answer: &[u8],
        hello: Hello,
    ) -> Result<(ClientAwaitingWelcome, Vec<u8>), TrpError> {
        crypto::read_handshake(&mut self.state, answer)?;
        let mut link = Link::new(self.state)?;
        let (_, bytes) = link.seal(ClientMessage::Hello(hello))?;
        Ok((ClientAwaitingWelcome { link, hello }, bytes))
    }
}

/// Browser side, step 2: `Hello` sent, waits for [`Welcome`].
#[derive(Debug)]
pub struct ClientAwaitingWelcome {
    link: Link,
    /// What was offered, to check the answer.
    hello: Hello,
}

impl ClientAwaitingWelcome {
    /// Reads the answer of the rover.
    ///
    /// # Errors
    /// [`TrpError::Closed`] if the rover refused the session (version, busy),
    /// [`TrpError::NoCommonVersion`] if it chose a version that was not
    /// offered, [`TrpError::UnexpectedMessage`] for anything but `Welcome`,
    /// and the decryption and decoding errors.
    pub fn receive(mut self, message: &[u8]) -> Result<(ClientSession, Welcome), TrpError> {
        let frame: Frame<ServerMessage> = self.link.open(message)?;
        match frame.message {
            ServerMessage::Welcome(welcome) => {
                let offered = self.hello.versions;
                if !(offered.min()..=offered.max()).contains(&welcome.version) {
                    return Err(TrpError::NoCommonVersion);
                }
                Ok((
                    Session::new(self.link, welcome.version, self.hello.channel),
                    welcome,
                ))
            }
            ServerMessage::Goodbye(reason) => Err(TrpError::Closed(reason)),
            _ => Err(TrpError::UnexpectedMessage("first answer is not Welcome")),
        }
    }
}

/// Side of an established session: fixes the message types sent and
/// received.
pub trait Side: sealed::Sealed {
    /// Messages this side sends.
    type Outgoing: Serialize;
    /// Messages this side receives.
    type Incoming: DeserializeOwned;
}

mod sealed {
    /// Only [`super::Client`] and [`super::Server`] are sides.
    pub trait Sealed {}
}

/// Browser side marker.
#[derive(Debug)]
pub enum Client {}

/// Rover side marker.
#[derive(Debug)]
pub enum Server {}

impl sealed::Sealed for Client {}
impl sealed::Sealed for Server {}

impl Side for Client {
    type Outgoing = ClientMessage;
    type Incoming = ServerMessage;
}

impl Side for Server {
    type Outgoing = ServerMessage;
    type Incoming = ClientMessage;
}

/// Established session (final typestate).
#[derive(Debug)]
pub struct Session<S: Side> {
    link: Link,
    version: u16,
    channel: Channel,
    side: PhantomData<S>,
}

/// Established session of the rover.
pub type ServerSession = Session<Server>;

/// Established session of the browser.
pub type ClientSession = Session<Client>;

impl<S: Side> Session<S> {
    const fn new(link: Link, version: u16, channel: Channel) -> Self {
        Self {
            link,
            version,
            channel,
            side: PhantomData,
        }
    }

    /// Negotiated version: a sender only emits the enum variants this version
    /// knows (see [`crate::wire`]).
    #[must_use]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Channel chosen in the `Hello`.
    #[must_use]
    pub const fn channel(&self) -> Channel {
        self.channel
    }

    /// Encrypts a message; returns its frame number (the client uses it to
    /// match `Ack` and `Outcome`) and the bytes to send.
    ///
    /// # Errors
    /// [`TrpError::FrameTooLarge`], [`TrpError::SequenceExhausted`] or a
    /// Noise failure.
    pub fn send(&mut self, message: S::Outgoing) -> Result<(u32, Vec<u8>), TrpError> {
        self.link.seal(message)
    }
}

impl Session<Server> {
    /// Decrypts a client frame.
    ///
    /// # Errors
    /// Decryption, decoding and numbering errors; a second `Hello` is
    /// [`TrpError::UnexpectedMessage`]; on the video channel, anything but
    /// `Ping` and `Goodbye` is [`TrpError::WrongChannel`].
    pub fn receive(&mut self, message: &[u8]) -> Result<Frame<ClientMessage>, TrpError> {
        let frame: Frame<ClientMessage> = self.link.open(message)?;
        match (&frame.message, self.channel) {
            (ClientMessage::Hello(_), _) => {
                Err(TrpError::UnexpectedMessage("Hello in an open session"))
            }
            (ClientMessage::Ping { .. } | ClientMessage::Goodbye, Channel::Video)
            | (_, Channel::Control) => Ok(frame),
            (_, Channel::Video) => Err(TrpError::WrongChannel(Channel::Video)),
        }
    }
}

impl Session<Client> {
    /// Decrypts a rover frame.
    ///
    /// # Errors
    /// Decryption, decoding and numbering errors; a second `Welcome` is
    /// [`TrpError::UnexpectedMessage`]; a video piece on the control channel,
    /// or anything but video, `Pong` and `Goodbye` on the video channel, is
    /// [`TrpError::WrongChannel`].
    pub fn receive(&mut self, message: &[u8]) -> Result<Frame<ServerMessage>, TrpError> {
        let frame: Frame<ServerMessage> = self.link.open(message)?;
        match (&frame.message, self.channel) {
            (ServerMessage::Welcome(_), _) => {
                Err(TrpError::UnexpectedMessage("Welcome in an open session"))
            }
            (ServerMessage::Video(_), Channel::Control) => {
                Err(TrpError::WrongChannel(Channel::Control))
            }
            (
                ServerMessage::Video(_) | ServerMessage::Pong { .. } | ServerMessage::Goodbye(_),
                Channel::Video,
            )
            | (_, Channel::Control) => Ok(frame),
            (_, Channel::Video) => Err(TrpError::WrongChannel(Channel::Video)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{VideoChunk, Welcome as WireWelcome};

    fn psk(byte: u8) -> Psk {
        Psk::from_bytes([byte; crypto::PSK_LEN])
    }

    fn hello() -> Hello {
        Hello {
            versions: VersionRange::CURRENT,
            channel: Channel::Control,
            takeover: false,
        }
    }

    /// Runs the whole opening; returns both sessions.
    fn open() -> (ClientSession, ServerSession) {
        let (client, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, m2) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let (client, m3) = client.finish(&m2, hello()).unwrap();
        let Negotiation::Agreed(auth) = server.receive_hello(&m3, VersionRange::CURRENT).unwrap()
        else {
            panic!("negotiation refused");
        };
        assert_eq!(auth.hello(), hello());
        let (server, m4) = auth.welcome(Timing::default()).unwrap();
        let (client, welcome) = client.receive(&m4).unwrap();
        assert_eq!(welcome.version, 1);
        assert_eq!(welcome.timing, Timing::default());
        (client, server)
    }

    #[test]
    fn full_session_exchanges_numbered_frames() {
        let (mut client, mut server) = open();
        // Hello was client frame 1.
        let (seq, bytes) = client.send(ClientMessage::Stop).unwrap();
        assert_eq!(seq, 2);
        let frame = server.receive(&bytes).unwrap();
        assert_eq!((frame.seq, frame.message), (2, ClientMessage::Stop));

        let (_, bytes) = server
            .send(ServerMessage::Ack {
                seq: 2,
                outcome: crate::wire::AckOutcome::Queued,
            })
            .unwrap();
        // Welcome was server frame 1.
        let frame = client.receive(&bytes).unwrap();
        assert_eq!(frame.seq, 2);
        assert_eq!(client.version(), server.version());
    }

    #[test]
    fn wrong_key_fails_from_the_first_message() {
        // The first message already carries an encrypted (empty) payload
        // keyed by the PSK: a rover with another key cannot read it.
        let (_, m1) = ClientHandshake::start(&psk(1)).unwrap();
        assert!(matches!(
            ServerHandshake::new(&psk(2)).unwrap().respond(&m1),
            Err(TrpError::Noise(_))
        ));
        // And a client with another key cannot read the answer of the rover.
        let (client, _) = ClientHandshake::start(&psk(1)).unwrap();
        let (_, other_m1) = ClientHandshake::start(&psk(2)).unwrap();
        let (_, m2) = ServerHandshake::new(&psk(2))
            .unwrap()
            .respond(&other_m1)
            .unwrap();
        assert!(matches!(
            client.finish(&m2, hello()),
            Err(TrpError::Noise(_))
        ));
    }

    #[test]
    fn replayed_first_message_does_not_authenticate() {
        // An eavesdropper replays message 1 of a real client: the rover
        // answers, but the attacker cannot produce a valid Hello.
        let (_, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, _) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let (attacker, fake_m1) = ClientHandshake::start(&psk(9)).unwrap();
        let (_, fake_m2) = ServerHandshake::new(&psk(9))
            .unwrap()
            .respond(&fake_m1)
            .unwrap();
        let (_, forged_hello) = attacker.finish(&fake_m2, hello()).unwrap();
        assert!(
            server
                .receive_hello(&forged_hello, VersionRange::CURRENT)
                .is_err()
        );
    }

    #[test]
    fn altered_replayed_or_reordered_frames_are_refused() {
        // Altered.
        let (mut client, mut server) = open();
        let (_, mut frame) = client.send(ClientMessage::Stop).unwrap();
        frame[0] ^= 1;
        assert!(matches!(server.receive(&frame), Err(TrpError::Noise(_))));

        // Reordered: the second frame before the first.
        let (mut client, mut server) = open();
        let _first = client.send(ClientMessage::Stop).unwrap();
        let (_, second) = client.send(ClientMessage::Resume).unwrap();
        assert!(matches!(server.receive(&second), Err(TrpError::Noise(_))));

        // Replayed: the same frame twice.
        let (mut client, mut server) = open();
        let (_, frame) = client.send(ClientMessage::Stop).unwrap();
        server.receive(&frame).unwrap();
        assert!(matches!(server.receive(&frame), Err(TrpError::Noise(_))));
    }

    #[test]
    fn no_common_version_gets_a_goodbye() {
        let (client, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, m2) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let future = Hello {
            versions: VersionRange::new(7, 9).unwrap(),
            ..hello()
        };
        let (client, m3) = client.finish(&m2, future).unwrap();
        let Negotiation::Refused { goodbye } =
            server.receive_hello(&m3, VersionRange::CURRENT).unwrap()
        else {
            panic!("negotiation accepted");
        };
        assert!(matches!(
            client.receive(&goodbye),
            Err(TrpError::Closed(GoodbyeReason::UnsupportedVersion))
        ));
    }

    #[test]
    fn version_outside_the_offer_is_refused_by_the_client() {
        let (client, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, m2) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let (client, _) = client.finish(&m2, hello()).unwrap();
        // A rover that answers with a version the client never offered.
        let mut rogue = server.link;
        let (_, welcome) = rogue
            .seal(ServerMessage::Welcome(WireWelcome {
                version: 42,
                timing: Timing::default(),
            }))
            .unwrap();
        assert!(matches!(
            client.receive(&welcome),
            Err(TrpError::NoCommonVersion)
        ));
    }

    #[test]
    fn messages_of_the_other_channel_are_refused() {
        let (mut client, mut server) = open();
        assert_eq!(server.channel(), Channel::Control);
        let (_, video) = server
            .send(ServerMessage::Video(VideoChunk {
                frame: 1,
                index: 0,
                count: 1,
                data: vec![1],
            }))
            .unwrap();
        assert!(matches!(
            client.receive(&video),
            Err(TrpError::WrongChannel(Channel::Control))
        ));

        let (client, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, m2) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let video_hello = Hello {
            channel: Channel::Video,
            ..hello()
        };
        let (client, m3) = client.finish(&m2, video_hello).unwrap();
        let Negotiation::Agreed(auth) = server.receive_hello(&m3, VersionRange::CURRENT).unwrap()
        else {
            panic!("negotiation refused");
        };
        let (mut server, m4) = auth.welcome(Timing::default()).unwrap();
        let (mut client, _) = client.receive(&m4).unwrap();
        let (_, ping) = client.send(ClientMessage::Ping { client_ms: 1 }).unwrap();
        server.receive(&ping).unwrap();
        let (_, stop) = client.send(ClientMessage::Stop).unwrap();
        assert!(matches!(
            server.receive(&stop),
            Err(TrpError::WrongChannel(Channel::Video))
        ));
    }

    #[test]
    fn busy_rover_refuses_an_authenticated_session() {
        let (client, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, m2) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let (client, m3) = client.finish(&m2, hello()).unwrap();
        let Negotiation::Agreed(auth) = server.receive_hello(&m3, VersionRange::CURRENT).unwrap()
        else {
            panic!("negotiation refused");
        };
        let goodbye = auth.refuse(GoodbyeReason::Busy).unwrap();
        assert!(matches!(
            client.receive(&goodbye),
            Err(TrpError::Closed(GoodbyeReason::Busy))
        ));
    }

    #[test]
    fn first_message_must_be_hello_and_only_once() {
        // A command instead of Hello.
        let (client, m1) = ClientHandshake::start(&psk(1)).unwrap();
        let (server, m2) = ServerHandshake::new(&psk(1)).unwrap().respond(&m1).unwrap();
        let mut link = Link::new(client.state_after(&m2)).unwrap();
        let (_, not_hello) = link.seal(ClientMessage::Stop).unwrap();
        assert!(matches!(
            server.receive_hello(&not_hello, VersionRange::CURRENT),
            Err(TrpError::UnexpectedMessage(_))
        ));

        // A second Hello in an open session.
        let (mut client, mut server) = open();
        let (_, again) = client.send(ClientMessage::Hello(hello())).unwrap();
        assert!(matches!(
            server.receive(&again),
            Err(TrpError::UnexpectedMessage(_))
        ));
    }

    impl ClientHandshake {
        /// Test helper: reads the answer without sending `Hello`.
        fn state_after(mut self, answer: &[u8]) -> snow::HandshakeState {
            crypto::read_handshake(&mut self.state, answer).unwrap();
            self.state
        }
    }
}
