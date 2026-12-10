//! The browser client against the real rover, without a browser (ADR 0015,
//! step 8 of its plan).
//!
//! The session logic of the pilot page (`terrarover-pilot-web`: the very Rust
//! code compiled to WebAssembly) runs natively, over a real TLS + WebSocket
//! connection, against the whole runtime in simulation (`run --sim` with
//! `[trp]`). The loop of `common::native` plays the part of `www/app.js`;
//! the reconnection decisions come from [`ReconnectPolicy`], as in the page.
//!
//! Each test checks one promise of ADR 0015 on the simulated motors, not on
//! the frames: what the rover does when the page drives, freezes, loses its
//! link, is replaced, closes, or holds a wrong key.

mod common;

use std::io::Read;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use common::native::{POLL, PageClock, Session, pace};
use common::{Running, Secrets, driven_forward, start, wait_until, wheels_stopped};
use terrarover::config::Config;
use terrarover_pilot_web::reconnect::{Ending, Next};
use terrarover_pilot_web::{ControlPilot, ReconnectPolicy, Update, VideoPilot};
use terrarover_trp::Psk;
use terrarover_trp::wire::Mode;

/// Half the forward power, as a stick pushed halfway.
const HALF: i16 = 500;

/// How long a test watches for a movement that must not happen.
const QUIET: Duration = Duration::from_millis(600);

/// Link timeout long enough to tell the dead-man (300 ms) and a held ghost
/// session apart from the end of the link.
const LONG_LINK: Duration = Duration::from_secs(3);

fn long_link(secrets: &Secrets) -> Config {
    let mut config = secrets.config();
    config.trp.link_timeout = LONG_LINK;
    config
}

/// Opens a control session as the page does and waits until it is open.
fn open_control(
    running: &Running,
    secrets: &Secrets,
    clock: PageClock,
    takeover: bool,
) -> Session<ControlPilot> {
    let mut session = connect_control(running, &secrets.psk, secrets, clock, takeover);
    session.run_until("control session open", Session::is_open);
    session
}

/// Starts a control session without waiting for its opening.
fn connect_control(
    running: &Running,
    psk: &Psk,
    secrets: &Secrets,
    clock: PageClock,
    takeover: bool,
) -> Session<ControlPilot> {
    let link = ControlPilot::new(psk, takeover, clock.now()).unwrap();
    Session::open(
        running.web_addr(),
        "/trp/control",
        &secrets.certificate,
        link,
        clock,
    )
}

/// Controls at rest, then pushed forward: the page arms its drive stream on
/// the release (ADR 0015 note 44), then drives until the wheels turn.
fn drive_forward(session: &mut Session<ControlPilot>, running: &Running) {
    session.call(|link, now| link.drive(0, 0, now)).unwrap();
    session.call(|link, now| link.drive(HALF, 0, now)).unwrap();
    session.run_until("wheels driven forward", |_| driven_forward(&running.world));
}

/// Sends a discrete order and waits for its second acknowledgement.
fn order(
    session: &mut Session<ControlPilot>,
    name: &str,
    send: impl FnOnce(&mut ControlPilot) -> Result<u32, terrarover_pilot_web::PilotError>,
) -> Option<&'static str> {
    let seq = session.call(|link, _| send(link)).unwrap();
    session.run_until(name, |s| s.outcome(seq).is_some());
    assert_eq!(
        session.ack(seq),
        Some(None),
        "{name}: queued by the adapter"
    );
    session.outcome(seq).unwrap()
}

/// Plays a stick held forward (read on every page loop, as `app.js` does)
/// while watching that the wheels stay still.
fn assert_stays_held(session: &mut Session<ControlPilot>, running: &Running, what: &str) {
    let until = Instant::now() + QUIET;
    while Instant::now() < until {
        session.call(|link, now| link.drive(HALF, 0, now)).unwrap();
        session.tick();
        assert!(wheels_stopped(&running.world), "{what}");
        std::thread::sleep(POLL);
    }
}

#[test]
fn page_drives_and_every_order_is_acknowledged() {
    let secrets = Secrets::new("pilot-orders");
    let config = secrets.config();
    let running = start(&config).unwrap();
    let clock = PageClock::new();
    let mut policy = ReconnectPolicy::new();
    let mut pilot = open_control(&running, &secrets, clock, false);

    // The page shows the timing announced by the rover's configuration.
    let millis = |d: Duration| u16::try_from(d.as_millis()).unwrap();
    assert!(pilot.saw(|u| *u
        == Update::Opened {
            version: 1,
            ping_period_ms: millis(config.trp.ping_period),
            link_timeout_ms: millis(config.trp.link_timeout),
            drive_refresh_ms: millis(config.trp.drive_refresh),
        }));
    policy.opened(config.trp.link_timeout);

    // Drive held, as long as the stick is pushed: the page repeats it (ticks
    // stay far below the 300 ms dead-man delay, even on a loaded machine).
    drive_forward(&mut pilot, &running);
    pilot.run_for(Duration::from_millis(500));
    assert!(
        driven_forward(&running.world),
        "held drive keeps the rover going"
    );
    assert!(pilot.saw_state("active:manual"));
    // Telemetry requested on opening shows the applied power.
    pilot.run_until("telemetry while driving", |s| {
        s.saw(|u| {
            matches!(u, Update::Telemetry { state, left, right, .. }
            if state == "active:manual" && *left > 0 && *right > 0)
        })
    });

    // Releasing the stick stops the rover.
    pilot.call(|link, now| link.drive(0, 0, now)).unwrap();
    pilot.run_until("wheels stopped on release", |_| {
        wheels_stopped(&running.world)
    });

    // Every discrete order gets both acknowledgements.
    assert_eq!(order(&mut pilot, "stop", ControlPilot::stop), None);
    assert_eq!(
        order(&mut pilot, "head", |link| link.point_head(30, 10)),
        None
    );
    assert_eq!(
        order(&mut pilot, "line following", |link| link
            .set_mode(Mode::LineFollowing)),
        None
    );
    pilot.run_until("line following announced", |s| {
        s.saw_state("active:line-following")
    });
    assert_eq!(order(&mut pilot, "stop", ControlPilot::stop), None);
    pilot.run_until("idle again", |s| s.saw_state("idle"));

    // Emergency stop, with the stick held through it and through the resume:
    // the rover must not start again before the stick is released.
    drive_forward(&mut pilot, &running);
    assert_eq!(
        order(&mut pilot, "emergency stop", ControlPilot::emergency_stop),
        None
    );
    pilot.run_until("halted announced", |s| s.saw_state("halted:emergency-stop"));
    assert!(wheels_stopped(&running.world));
    pilot.call(|link, now| link.drive(HALF, 0, now)).unwrap();
    assert_eq!(order(&mut pilot, "resume", ControlPilot::resume), None);
    assert_stays_held(&mut pilot, &running, "held stick after resume");
    drive_forward(&mut pilot, &running);

    // Orderly close: the rover stops, the page stays where it is.
    pilot.close();
    assert_eq!(pilot.ending(), Some(Ending::Local));
    assert_eq!(policy.ended(Ending::Local, true, clock.now()), Next::Stay);
    wait_until("wheels stopped after goodbye", || {
        wheels_stopped(&running.world)
    });
    running.runtime.shutdown().unwrap();
}

#[test]
fn frozen_page_is_stopped_by_the_dead_man_before_the_link_ends() {
    let secrets = Secrets::new("pilot-frozen");
    let config = long_link(&secrets);
    let running = start(&config).unwrap();
    let mut pilot = open_control(&running, &secrets, PageClock::new(), false);
    drive_forward(&mut pilot, &running);

    // The page freezes: no tick, no repetition, no ping; the socket stays
    // open. The dead-man (300 ms) stops the rover long before the link
    // timeout (3 s) would.
    let frozen = Instant::now();
    wait_until("dead-man stop", || wheels_stopped(&running.world));
    let stopped_after = frozen.elapsed();
    assert!(
        stopped_after < LONG_LINK / 2,
        "stopped after {stopped_after:?}"
    );

    // The page wakes up with the stick still held: it reads the controls
    // before its timer fires (`loop` of `app.js`).
    pilot.call(|link, now| link.drive(HALF, 0, now)).unwrap();
    // Its session is still open and answered.
    let pongs = pilot.updates().len();
    pilot.run_until("pong after the freeze", |s| {
        s.updates()[pongs..]
            .iter()
            .any(|u| matches!(u, Update::Pong { .. }))
    });
    assert!(pilot.is_open());
    assert!(!pilot.saw(|u| matches!(u, Update::LinkLost | Update::Closed { .. })));
    // The stick still held does not restart the rover: the held order is
    // stale (ADR 0015 note 50), or the page already saw the rover leave
    // manual driving (note 44), whichever comes first; a release is needed.
    assert_stays_held(&mut pilot, &running, "page woken up");
    running.runtime.shutdown().unwrap();
}

#[test]
fn lost_page_takes_its_own_ghost_back() {
    let secrets = Secrets::new("pilot-ghost");
    let config = long_link(&secrets);
    let running = start(&config).unwrap();
    let clock = PageClock::new();
    let mut policy = ReconnectPolicy::new();
    let mut lost = open_control(&running, &secrets, clock, false);
    policy.opened(LONG_LINK);
    drive_forward(&mut lost, &running);

    // The network drops: the old session goes silent (never ticked again,
    // its socket left open: a half-open connection for the rover), and the
    // page tells its policy at once, as when its socket falls before the
    // link timeout. The rover still holds the ghost for 3 s; the dead-man,
    // the 1 s retry delay and the handshake take about 1.5 s of it.
    wait_until("dead-man stop", || wheels_stopped(&running.world));
    let Next::Retry { delay_ms } = policy.ended(Ending::Lost, true, clock.now()) else {
        panic!("a lost session that had opened is retried");
    };
    std::thread::sleep(Duration::from_millis(delay_ms));

    // Another device without takeover is refused: the ghost is still held.
    let mut other = connect_control(&running, &secrets.psk, &secrets, clock, false);
    other.run_until("other device refused", Session::has_ended);
    assert_eq!(other.ending(), Some(Ending::Busy));

    // The page itself reconnects with a takeover, granted by the policy
    // within the ghost window, and replaces its own ghost.
    let takeover = policy.takeover(clock.now());
    assert!(takeover, "within the ghost window");
    let mut back = open_control(&running, &secrets, clock, takeover);
    policy.opened(LONG_LINK);

    // A stick held through the reconnection does not restart the rover.
    assert_stays_held(&mut back, &running, "held stick after reconnection");
    drive_forward(&mut back, &running);
    drop(lost);
    running.runtime.shutdown().unwrap();
}

#[test]
fn second_device_is_busy_until_it_takes_over() {
    let secrets = Secrets::new("pilot-busy");
    // A dead-man delay longer than any blocking connection of the other
    // device, during which the first page is not ticked.
    let mut config = long_link(&secrets);
    config.trp.drive_refresh = Duration::from_secs(1);
    let running = start(&config).unwrap();
    let clock = PageClock::new();
    let mut first = open_control(&running, &secrets, clock, false);
    let mut first_policy = ReconnectPolicy::new();
    first_policy.opened(config.trp.link_timeout);
    drive_forward(&mut first, &running);

    // A second device is refused and offered « Prendre la main »; the
    // first one keeps driving.
    let mut second = connect_control(&running, &secrets.psk, &secrets, clock, false);
    pace("second device refused", || {
        first.tick();
        second.tick();
        second.has_ended()
    });
    assert!(!second.ever_open());
    let mut second_policy = ReconnectPolicy::new();
    assert_eq!(
        second_policy.ended(second.ending().unwrap(), false, clock.now()),
        Next::Busy
    );
    assert!(first.is_open());
    assert!(driven_forward(&running.world), "first device still drives");

    // « Prendre la main »: the second device takes over, the rover stops,
    // the first device is told it was replaced.
    let mut taker = connect_control(&running, &secrets.psk, &secrets, clock, true);
    pace("takeover", || {
        first.tick();
        taker.tick();
        taker.is_open() && first.has_ended()
    });
    assert_eq!(first.ending(), Some(Ending::Replaced));
    assert_eq!(
        first_policy.ended(Ending::Replaced, true, clock.now()),
        Next::Replaced
    );
    wait_until("rover stopped on takeover", || {
        wheels_stopped(&running.world)
    });
    drive_forward(&mut taker, &running);
    running.runtime.shutdown().unwrap();
}

#[test]
fn video_session_shows_the_camera_while_it_pings() {
    let secrets = Secrets::new("pilot-video");
    let config = secrets.config();
    let running = start(&config).unwrap();
    let clock = PageClock::new();
    // The page opens the video after the control session, with a takeover.
    let mut control = open_control(&running, &secrets, clock, false);
    let link = VideoPilot::new(&secrets.psk, true, clock.now()).unwrap();
    let mut video = Session::open(
        running.web_addr(),
        "/trp/video",
        &secrets.certificate,
        link,
        clock,
    );
    pace("first image", || {
        control.tick();
        video.tick();
        !video.images().is_empty()
    });
    assert!(running.world.camera().is_running());
    // The simulated camera sends a minimal JPEG: start and end markers.
    assert_eq!(video.images()[0], [0xFF, 0xD8, 0xFF, 0xD9]);

    // Kept alive by its own pings beyond the link timeout.
    let images = video.images().len();
    let until = Instant::now() + config.trp.link_timeout * 2;
    while Instant::now() < until {
        control.tick();
        video.tick();
        std::thread::sleep(POLL);
    }
    assert!(video.is_open(), "{:?}", video.updates());
    assert!(video.images().len() > images, "images keep coming");

    // Closing the video turns the camera off; the control session lives on.
    video.close();
    pace("camera off", || {
        control.tick();
        !running.world.camera().is_running()
    });
    control.run_for(config.trp.link_timeout);
    assert!(control.is_open(), "{:?}", control.updates());
    running.runtime.shutdown().unwrap();
}

#[test]
fn wrong_key_changes_nothing_and_asks_for_the_key() {
    let secrets = Secrets::new("pilot-wrong-key");
    let running = start(&secrets.config()).unwrap();
    let clock = PageClock::new();
    let mut freenove = TcpStream::connect(running.runtime.command_addr().unwrap()).unwrap();

    let wrong = Psk::from_bytes([7; 32]);
    let mut pilot = connect_control(&running, &wrong, &secrets, clock, false);
    pilot.run_until("wrong key refused", Session::has_ended);
    assert!(!pilot.ever_open());
    let ending = pilot.ending().unwrap();
    assert_eq!(
        ReconnectPolicy::new().ended(ending, false, clock.now()),
        Next::AskKey
    );

    // A failed handshake does not suspend Freenove (ADR 0015 § 7): its
    // client stays connected.
    freenove
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let mut buffer = [0_u8; 64];
    match freenove.read(&mut buffer) {
        Ok(read) => assert!(read > 0, "Freenove client closed"),
        Err(error) => assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "Freenove client closed: {error}"
        ),
    }
    assert!(wheels_stopped(&running.world));
    running.runtime.shutdown().unwrap();
}

#[test]
fn shutdown_says_goodbye_and_the_page_retries_without_takeover() {
    let secrets = Secrets::new("pilot-shutdown");
    let config = secrets.config();
    let running = start(&config).unwrap();
    let clock = PageClock::new();
    let mut policy = ReconnectPolicy::new();
    let mut pilot = open_control(&running, &secrets, clock, false);
    policy.opened(config.trp.link_timeout);
    drive_forward(&mut pilot, &running);

    let Running {
        runtime,
        world,
        recorder: _recorder,
        _pump,
    } = running;
    runtime.shutdown().unwrap();
    assert!(wheels_stopped(&world));

    pilot.run_until("goodbye of the rover", Session::has_ended);
    assert_eq!(pilot.ending(), Some(Ending::ClosedByRover));
    assert!(pilot.saw(|u| *u == Update::Closed { reason: "shutdown" }));
    // Worth retrying (the service restarts), but no ghost to take over.
    assert!(matches!(
        policy.ended(Ending::ClosedByRover, true, clock.now()),
        Next::Retry { .. }
    ));
    assert!(!policy.takeover(clock.now()));
}
