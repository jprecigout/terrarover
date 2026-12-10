//! Threads of the running rover (`docs/architecture.md` § 10, ADR 0003).
//!
//! | Thread | Role | Communication |
//! |---|---|---|
//! | caller (`main`) | start, signals ([`SignalHandler`]), ordered shutdown, `join` | sends `Shutdown` |
//! | `control` | sole owner of the [`Rover`]: drains the commands, `tick()`, heartbeat, every 50 ms on absolute deadlines | `Receiver<Request>`, observers |
//! | `supervisor` | [`Supervisor`]: loop watchdog, repeated cut-off while the [`TripFlag`] is raised | `Arc<Heartbeat>`, `Arc<TripFlag>`, `Arc<dyn EmergencyStop>`, `SyncSender<Request>` |
//! | `remote-cmd` | Freenove command server | `SyncSender<Request>`, `Receiver<RoverEvent>`, `Arc<RemoteArbiter>` (suspended while a TRP session drives) |
//! | `remote-video` | Freenove video server | `Arc<SharedCamera>` (camera shared with the TRP video session), `Arc<RemoteArbiter>` |
//! | `remote-web` | HTTPS server of the browser client (`[trp]`, ADR 0015): TLS, pilot page, Noise handshake | `SessionQueue` ×2 |
//! | `remote-trp-ctl` | TRP control session | `SessionInbox`, `SyncSender<Request>`, `Receiver<RoverEvent>` (own filter), `Arc<RemoteArbiter>`, `Arc<RequestIds>` |
//! | `remote-trp-video` | TRP video session | `SessionInbox`, `Arc<SharedCamera>` |
//!
//! Every queue is bounded (`sync_channel`) and every producer uses
//! `try_send`, so the control loop never waits for the network. The command
//! queue carries [`Request`]s: a request with an identifier gets its outcome
//! back as `RoverEvent::CommandOutcome` (ADR 0016); every producer of this
//! module sends anonymous requests.
//!
//! Shutdown is ordered: `Shutdown` is queued, the control loop finishes its
//! safe-stop sequence and drops the rover (motors braked, then the drive
//! train zeroes its channels), then the supervisor and the servers are
//! stopped and joined. Whatever happens (error, panic, stuck loop), the
//! [`Runtime`] cuts every PCA9685 output when it is dropped (RAII), which is
//! why the release profile keeps `panic = "unwind"` (ADR 0007).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use terrarover_core::command::{Command, Request, RequestIds};
use terrarover_core::event::{IndicatorObserver, IndicatorPorts, RoverEvent, RoverObserver};
use terrarover_core::ports::{Camera, CameraSettings, Clock, EmergencyStop};
use terrarover_core::safety::{Heartbeat, LoopWatchdog, TripFlag};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_core::{Rover, RoverPorts};
use terrarover_remote::freenove::{FreenoveRemoteServer, VideoServer, VideoServerConfig};
use terrarover_remote::trp::{TrpControlServer, TrpControlSetup, TrpVideoServer, TrpVideoSetup};
use terrarover_remote::web::{
    TlsServerConfig, WebServer, WebSetup, session_queue, tls_config_from_pem,
};
use terrarover_remote::{RemoteArbiter, ServerHandle, SharedCamera};
use terrarover_trp::Psk;

use crate::config::Config;
use crate::observers::{ChannelObserver, LogObserver, trp_events};
use crate::pilot_site;

/// Everything a composition (hardware or simulation) hands to the runtime.
pub struct RuntimeParts {
    /// Ports owned by the rover.
    pub rover: RoverPorts,
    /// Buzzer and LEDs, given to the [`IndicatorObserver`] (ADR 0012).
    pub indicators: IndicatorPorts,
    /// Camera streamed by the video server, if any.
    pub camera: Option<Arc<dyn Camera>>,
    /// Capture settings used when a video client connects.
    pub capture: CameraSettings,
    /// Flag shared with the PWM adapters (ADR 0011).
    pub trip_flag: Arc<TripFlag>,
    /// Additional observers (tests, future tools).
    pub observers: Vec<Box<dyn RoverObserver>>,
}

impl std::fmt::Debug for RuntimeParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeParts")
            .field("camera", &self.camera.is_some())
            .field("capture", &self.capture)
            .field("observers", &self.observers.len())
            .finish_non_exhaustive()
    }
}

/// Running rover: every thread of the table above.
///
/// Facade pattern: `start`, `run_until_signal` and `shutdown` hide the
/// threads, channels and shared flags from `main` and from the tests.
/// RAII pattern: dropping it performs the ordered shutdown if
/// [`Runtime::shutdown`] was not called, then cuts every actuator output.
pub struct Runtime {
    commands: SyncSender<Request>,
    control: Option<JoinHandle<()>>,
    /// Never receives anything: the control thread holds the sender, so the
    /// channel disconnects exactly when that thread ends, even by panic.
    control_done: Receiver<()>,
    supervisor: Option<Worker>,
    remote: Option<ServerHandle>,
    video: Option<ServerHandle>,
    trip_flag: Arc<TripFlag>,
    heartbeat: Arc<Heartbeat>,
    /// Events lost per network adapter (queue full), logged at shutdown.
    dropped_events: Vec<(&'static str, Arc<AtomicU64>)>,
    /// Browser client threads (`remote-web`, `remote-trp-ctl`,
    /// `remote-trp-video`), empty when `[trp]` is disabled.
    trp: Vec<ServerHandle>,
    shutdown_sent: bool,
    shutdown_timeout: Duration,
    stopped: bool,
    /// Declared last: dropped (and the outputs cut) after everything else.
    cut_off: CutOffGuard,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("command_addr", &self.command_addr())
            .field("video_addr", &self.video_addr())
            .field("web_addr", &self.web_addr())
            .field("stopped", &self.stopped)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Builds the rover and starts every thread.
    ///
    /// # Errors
    /// The rover cannot put its actuators in a safe position (the outputs are
    /// then cut), a server cannot listen on its address, or a thread cannot
    /// be created. Already started threads are stopped.
    pub fn start(parts: RuntimeParts, config: &Config) -> anyhow::Result<Self> {
        let emergency = Arc::clone(&parts.rover.emergency);
        let clock = Arc::clone(&parts.rover.clock);
        // From here on, any early return cuts the outputs.
        let cut_off = CutOffGuard(Arc::clone(&emergency));
        let period = config.rover.control.period;
        // Secrets first: a missing or too open key, or an invalid
        // certificate, stops the start-up before any thread exists.
        let trp_secrets = if config.trp.enabled {
            Some(load_trp_secrets(&config.trp)?)
        } else {
            None
        };

        let mut rover =
            Rover::new(parts.rover, config.rover.clone()).context("rover initialisation failed")?;
        rover.subscribe(Box::new(LogObserver));
        rover.subscribe(Box::new(IndicatorObserver::new(parts.indicators)));
        for observer in parts.observers {
            rover.subscribe(observer);
        }

        let (commands, command_rx) = sync_channel(config.runtime.command_queue);
        let mut dropped_events = Vec::new();
        // One camera, shared by the Freenove and TRP video servers: it runs
        // while at least one of them streams (ADR 0015 § 8).
        let camera = parts
            .camera
            .as_ref()
            .map(|camera| Arc::new(SharedCamera::new(Arc::clone(camera))));
        // Shared by the Freenove servers and the TRP adapter (ADR 0015 § 7):
        // one decides which protocol may drive.
        let arbiter = Arc::new(RemoteArbiter::new(
            Arc::clone(&clock),
            config.remote.resume_delay,
        ));
        let remote = if config.remote.enabled {
            let (event_tx, event_rx) = sync_channel(config.runtime.event_queue);
            let relay = ChannelObserver::new(event_tx);
            dropped_events.push(("freenove", relay.dropped()));
            rover.subscribe(Box::new(relay));
            // The servers poll at the control period: same reaction time
            // to a stop request as the control loop.
            let server = FreenoveRemoteServer::bind(
                config.remote.command_address,
                config.remote.command_server(period),
            )?
            .with_arbiter(Arc::clone(&arbiter));
            Some(server.spawn(commands.clone(), event_rx)?)
        } else {
            None
        };
        let video = match (
            &camera,
            config.remote.enabled && config.remote.video_enabled,
        ) {
            (Some(camera), true) => {
                let server = VideoServer::bind(
                    config.remote.video_address,
                    Arc::clone(camera),
                    VideoServerConfig {
                        max_frame_rate: config.remote.max_frame_rate,
                        poll_interval: period,
                        write_timeout: config.remote.write_timeout,
                        capture: Some(parts.capture.clone()),
                    },
                )?
                .with_arbiter(Arc::clone(&arbiter));
                Some(server.spawn()?)
            }
            _ => None,
        };

        // One allocator, for every adapter that correlates its requests
        // (ADR 0016); today the TRP control session only.
        let request_ids = Arc::new(RequestIds::new());
        let trp = if let Some(secrets) = trp_secrets {
            let (event_tx, event_rx) = sync_channel(config.runtime.event_queue);
            let relay = ChannelObserver::with_filter(event_tx, trp_events);
            dropped_events.push(("trp", relay.dropped()));
            rover.subscribe(Box::new(relay));
            start_trp(TrpParts {
                config,
                secrets,
                ids: request_ids,
                commands: commands.clone(),
                events: event_rx,
                arbiter: Arc::clone(&arbiter),
                camera: camera.clone(),
                capture: parts.capture.clone(),
                clock: Arc::clone(&clock),
            })?
        } else {
            Vec::new()
        };

        let heartbeat = Arc::new(Heartbeat::new());
        let supervisor = Supervisor::new(
            LoopWatchdog::new(config.runtime.loop_watchdog_timeout),
            Arc::clone(&heartbeat),
            Arc::clone(&parts.trip_flag),
            emergency,
            commands.clone(),
            Arc::clone(&clock),
        );
        let supervisor_period = config.runtime.supervisor_period;
        let supervisor = Worker::spawn("supervisor", move |stop| {
            supervisor.run(supervisor_period, stop);
        })?;

        let control_loop = ControlLoop {
            commands: command_rx,
            heartbeat: Arc::clone(&heartbeat),
            trip_flag: Arc::clone(&parts.trip_flag),
            clock,
            period,
        };
        let (done_tx, control_done) = sync_channel::<()>(0);
        let control = std::thread::Builder::new()
            .name("control".to_owned())
            .spawn(move || {
                let _done = done_tx;
                control_loop.run(rover);
            })
            .context("cannot start the control thread")?;

        let runtime = Self {
            commands,
            control: Some(control),
            control_done,
            supervisor: Some(supervisor),
            remote,
            video,
            trp,
            trip_flag: parts.trip_flag,
            heartbeat,
            dropped_events,
            shutdown_sent: false,
            shutdown_timeout: config.runtime.shutdown_timeout,
            stopped: false,
            cut_off,
        };
        tracing::info!(
            command = ?runtime.command_addr(),
            video = ?runtime.video_addr(),
            web = ?runtime.web_addr(),
            "runtime started"
        );
        Ok(runtime)
    }

    /// Sender of the command queue (same queue as the network and the supervisor).
    #[must_use]
    pub fn commands(&self) -> SyncSender<Request> {
        self.commands.clone()
    }

    /// Address of the command server, if running.
    #[must_use]
    pub fn command_addr(&self) -> Option<SocketAddr> {
        self.remote.as_ref().map(ServerHandle::local_addr)
    }

    /// Address of the video server, if running.
    #[must_use]
    pub fn video_addr(&self) -> Option<SocketAddr> {
        self.video.as_ref().map(ServerHandle::local_addr)
    }

    /// Address of the HTTPS server of the browser client, if running.
    #[must_use]
    pub fn web_addr(&self) -> Option<SocketAddr> {
        self.trp.first().map(ServerHandle::local_addr)
    }

    /// Flag raised by the loop watchdog.
    #[must_use]
    pub fn trip_flag(&self) -> Arc<TripFlag> {
        Arc::clone(&self.trip_flag)
    }

    /// Heartbeat written by the control loop.
    #[must_use]
    pub fn heartbeat(&self) -> Arc<Heartbeat> {
        Arc::clone(&self.heartbeat)
    }

    /// Waits up to `timeout` for the control thread to end; returns `true`
    /// once it has ended (after `Shutdown`, or by panic).
    #[must_use]
    pub fn wait_control(&self, timeout: Duration) -> bool {
        matches!(
            self.control_done.recv_timeout(timeout),
            Err(RecvTimeoutError::Disconnected)
        )
    }

    /// Runs until SIGINT or SIGTERM (or until the control loop ends on its
    /// own, which only a panic can cause), then shuts down.
    ///
    /// # Errors
    /// See [`Runtime::shutdown`].
    pub fn run_until_signal(self, signals: &mut SignalHandler) -> anyhow::Result<()> {
        loop {
            if let Some(signal) = signals.poll() {
                tracing::info!(signal, "termination signal received");
                break;
            }
            if self.wait_control(SIGNAL_POLL) {
                tracing::error!("the control loop ended unexpectedly");
                break;
            }
        }
        self.shutdown()
    }

    /// Ordered shutdown: queues [`Command::Shutdown`], waits for the control
    /// loop (bounded by `runtime.shutdown_timeout`), stops and joins every
    /// other thread, then cuts the outputs.
    ///
    /// # Errors
    /// A thread panicked, or the control loop did not finish in time (the
    /// outputs are cut anyway and the stuck thread is left behind).
    pub fn shutdown(mut self) -> anyhow::Result<()> {
        self.stop_all()
    }

    fn stop_all(&mut self) -> anyhow::Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        let mut errors = Vec::new();

        self.send_shutdown();
        if self.wait_control(self.shutdown_timeout) {
            if let Some(control) = self.control.take() {
                if control.join().is_err() {
                    errors.push("the control thread panicked".to_owned());
                    self.cut_off.cut();
                }
            }
        } else {
            errors.push(format!(
                "the control loop did not stop within {:?}",
                self.shutdown_timeout
            ));
            // Do not wait for the other threads to cut the motors.
            self.cut_off.cut();
        }
        if let Some(supervisor) = self.supervisor.take() {
            if let Err(error) = supervisor.join() {
                errors.push(error.to_string());
            }
        }
        let servers: Vec<ServerHandle> = [self.remote.take(), self.video.take()]
            .into_iter()
            .flatten()
            .chain(std::mem::take(&mut self.trp))
            .collect();
        // Every server is asked first, then joined: their last writes (a
        // goodbye to a dead peer, a handshake in progress) overlap instead
        // of adding up against the systemd stop timeout.
        for server in &servers {
            server.request_stop();
        }
        for server in servers {
            if let Err(error) = server.join() {
                errors.push(error.to_string());
            }
        }
        for (adapter, dropped) in &self.dropped_events {
            let dropped = dropped.load(Ordering::Relaxed);
            if dropped > 0 {
                tracing::info!(
                    adapter,
                    dropped,
                    "events not relayed to the network (queue full)"
                );
            }
        }
        tracing::info!("runtime stopped");
        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }

    /// Queues `Shutdown` once, retrying while the queue is full (bounded by
    /// the shutdown timeout).
    fn send_shutdown(&mut self) {
        if self.shutdown_sent {
            return;
        }
        self.shutdown_sent = true;
        let deadline = Instant::now() + self.shutdown_timeout;
        while let Err(TrySendError::Full(_)) = self.commands.try_send(Command::Shutdown.into()) {
            if Instant::now() >= deadline {
                tracing::error!("command queue full, Shutdown not queued");
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Never panic in `Drop`; `cut_off` is dropped right after.
        if let Err(error) = self.stop_all() {
            tracing::error!(error = %error, "abnormal shutdown");
        }
    }
}

/// Granularity of the signal polling in [`Runtime::run_until_signal`].
const SIGNAL_POLL: Duration = Duration::from_millis(100);

/// Turns SIGINT and SIGTERM into a shutdown request.
///
/// Installing it replaces the default action of these signals (immediate
/// termination, which would skip every `Drop`): the process then shuts down
/// through [`Runtime::run_until_signal`], which queues
/// [`Command::Shutdown`]. A stuck shutdown is still bounded by
/// `runtime.shutdown_timeout`, and systemd's `ExecStopPost=terrarover stop`
/// covers SIGKILL.
pub struct SignalHandler {
    signals: Signals,
}

impl std::fmt::Debug for SignalHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalHandler").finish_non_exhaustive()
    }
}

impl SignalHandler {
    /// Registers the handler for SIGINT and SIGTERM.
    ///
    /// # Errors
    /// The handlers cannot be registered.
    pub fn install() -> anyhow::Result<Self> {
        let signals = Signals::new([SIGINT, SIGTERM]).context("cannot install signal handlers")?;
        Ok(Self { signals })
    }

    /// Returns the first termination signal received since the last call, if any.
    pub fn poll(&mut self) -> Option<i32> {
        self.signals.pending().next()
    }
}

/// Loop watchdog of the control thread (ADR 0011, safety layer 4).
///
/// Once per period: if the control loop has not beaten for longer than the
/// watchdog timeout, raise the [`TripFlag`] **then** cut every output through
/// the independent [`EmergencyStop`], and queue [`Command::WatchdogTripped`]
/// (retried while the queue is full). While the flag stays raised the cut-off
/// is repeated, so that a write already under way when the flag was raised
/// cannot keep a motor powered for more than one period.
pub struct Supervisor {
    watchdog: LoopWatchdog,
    heartbeat: Arc<Heartbeat>,
    trip_flag: Arc<TripFlag>,
    emergency: Arc<dyn EmergencyStop>,
    commands: SyncSender<Request>,
    clock: Arc<dyn Clock>,
    notify_pending: bool,
    cut_failing: bool,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("watchdog", &self.watchdog)
            .field("notify_pending", &self.notify_pending)
            .finish_non_exhaustive()
    }
}

/// Outcome of one [`Supervisor::check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorStatus {
    /// The control loop beats normally (or has not beaten yet).
    Healthy,
    /// The loop just stalled: flag raised, outputs cut.
    Tripped,
    /// The flag is still raised: outputs cut again.
    Holding,
}

impl Supervisor {
    /// Creates a supervisor; `commands` is the regular command queue.
    #[must_use]
    pub fn new(
        watchdog: LoopWatchdog,
        heartbeat: Arc<Heartbeat>,
        trip_flag: Arc<TripFlag>,
        emergency: Arc<dyn EmergencyStop>,
        commands: SyncSender<Request>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            watchdog,
            heartbeat,
            trip_flag,
            emergency,
            commands,
            clock,
            notify_pending: false,
            cut_failing: false,
        }
    }

    /// Performs one supervision step.
    pub fn check(&mut self) -> SupervisorStatus {
        let status = if self.trip_flag.is_raised() {
            self.cut();
            SupervisorStatus::Holding
        } else if self.watchdog.check(self.clock.now(), &self.heartbeat) {
            // Order matters (ADR 0011): the adapters must see the flag
            // before the cut-off, so that no new write follows it.
            self.trip_flag.raise();
            tracing::error!("control loop stalled: actuators cut");
            self.cut();
            self.notify_pending = true;
            SupervisorStatus::Tripped
        } else {
            SupervisorStatus::Healthy
        };
        if self.notify_pending {
            match self.commands.try_send(Command::WatchdogTripped.into()) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => self.notify_pending = false,
                // Retried at the next period; the outputs stay cut meanwhile.
                Err(TrySendError::Full(_)) => {}
            }
        }
        status
    }

    /// Calls [`Supervisor::check`] every `period` until `stop` becomes `true`.
    pub fn run(mut self, period: Duration, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(period);
            self.check();
        }
    }

    fn cut(&mut self) {
        match self.emergency.cut_all() {
            Ok(()) => self.cut_failing = false,
            Err(error) => {
                // Logged once per failure streak: retried every period.
                if !self.cut_failing {
                    tracing::error!(%error, "emergency cut-off failed");
                }
                self.cut_failing = true;
            }
        }
    }
}

/// Body of the `control` thread.
struct ControlLoop {
    commands: Receiver<Request>,
    heartbeat: Arc<Heartbeat>,
    trip_flag: Arc<TripFlag>,
    clock: Arc<dyn Clock>,
    period: Duration,
}

impl ControlLoop {
    fn run(self, mut rover: Rover) {
        let mut deadline = Instant::now();
        let mut late_cycles: u64 = 0;
        loop {
            self.drain_commands(&mut rover);
            let status = rover.tick();
            self.heartbeat.beat(self.clock.now());
            if status.finished {
                break;
            }
            // Absolute deadlines: no drift. A late cycle is counted and the
            // schedule restarts from now, never caught up in a burst.
            deadline += self.period;
            let now = Instant::now();
            if now > deadline {
                late_cycles += 1;
                if late_cycles.is_power_of_two() {
                    tracing::warn!(late_cycles, late = ?(now - deadline), "control cycle overran");
                }
                deadline = now;
            } else {
                std::thread::sleep(deadline - now);
            }
        }
        tracing::info!(late_cycles, "control loop finished");
        // Dropping the rover brakes the motors, then the drive train zeroes
        // its channels (RAII, safety layer 5).
        drop(rover);
    }

    fn drain_commands(&self, rover: &mut Rover) {
        loop {
            match self.commands.try_recv() {
                Ok(request) => apply_request(rover, request, &self.trip_flag),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    // Nobody can send commands any more: stop safely.
                    if rover.state() != RoverState::ShuttingDown {
                        apply_request(rover, Command::Shutdown.into(), &self.trip_flag);
                    }
                    return;
                }
            }
        }
    }
}

/// Applies one request; lowers the trip flag when a `Resume` is accepted
/// from `Halted(LoopStalled)`, before the next tick (ADR 0011, point 4):
/// `handle_request` never writes in that case (ADR 0013), so the order
/// "flag lowered, then write" holds.
fn apply_request(rover: &mut Rover, request: Request, trip_flag: &TripFlag) {
    let resumes_stall = request.command == Command::Resume
        && rover.state() == RoverState::Halted(HaltReason::LoopStalled);
    // A refusal is already published as `RoverEvent::CommandRejected` (and
    // `CommandOutcome` when the request carries an identifier).
    if rover.handle_request(request).is_ok() && resumes_stall {
        trip_flag.clear();
        tracing::info!("watchdog trip cleared by Resume");
    }
}

/// Background thread stopped by a shared flag; stopped and joined when
/// dropped (RAII pattern), e.g. when a later step of `Runtime::start` fails.
struct Worker {
    name: &'static str,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn(
        name: &'static str,
        body: impl FnOnce(&AtomicBool) + Send + 'static,
    ) -> anyhow::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || body(&flag))
            .with_context(|| format!("cannot start the {name} thread"))?;
        Ok(Self {
            name,
            stop,
            thread: Some(thread),
        })
    }

    fn join(mut self) -> anyhow::Result<()> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> anyhow::Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| anyhow!("the {} thread panicked", self.name)),
            None => Ok(()),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(error) = self.stop_and_join() {
            tracing::error!(%error, "worker thread ended abnormally");
        }
    }
}

/// Cuts every actuator output when dropped (RAII pattern).
struct CutOffGuard(Arc<dyn EmergencyStop>);

impl CutOffGuard {
    fn cut(&self) {
        if let Err(error) = self.0.cut_all() {
            tracing::error!(%error, "final cut-off failed");
        }
    }
}

impl Drop for CutOffGuard {
    fn drop(&mut self) {
        self.cut();
    }
}

/// Key and TLS configuration of the browser client, read before any thread.
struct TrpSecrets {
    psk: Psk,
    tls: Arc<TlsServerConfig>,
}

/// Reads the secrets of `[trp]`: each secret file is opened once, checked
/// (mode 600, folder not writable by others) and read from that descriptor
/// into memory erased after use (`crate::secrets`).
fn load_trp_secrets(trp: &crate::config::TrpConfig) -> anyhow::Result<TrpSecrets> {
    let psk = crate::secrets::load_psk(&trp.psk_file).context("[trp] psk_file")?;
    let key = crate::secrets::read_private(&trp.web.key_file).context("[trp.web] key_file")?;
    // The certificate is public: an ordinary read.
    let certificate = std::fs::read(&trp.web.cert_file).with_context(|| {
        format!(
            "[trp.web] cert_file: cannot read {}",
            trp.web.cert_file.display()
        )
    })?;
    let tls = tls_config_from_pem(&certificate, &key).context("[trp.web] TLS")?;
    Ok(TrpSecrets { psk, tls })
}

/// What the browser client threads need (ADR 0015 § 9).
struct TrpParts<'a> {
    config: &'a Config,
    secrets: TrpSecrets,
    ids: Arc<RequestIds>,
    commands: SyncSender<Request>,
    events: Receiver<RoverEvent>,
    arbiter: Arc<RemoteArbiter>,
    camera: Option<Arc<SharedCamera>>,
    capture: CameraSettings,
    clock: Arc<dyn Clock>,
}

/// Starts `remote-web`, `remote-trp-ctl` and, with a camera,
/// `remote-trp-video`; the web server comes first in the returned list.
fn start_trp(parts: TrpParts<'_>) -> anyhow::Result<Vec<ServerHandle>> {
    let TrpParts {
        config,
        secrets,
        ids,
        commands,
        events,
        arbiter,
        camera,
        capture,
        clock,
    } = parts;
    let trp = &config.trp;
    let TrpSecrets { psk, tls } = secrets;
    let (control_queue, control_inbox) = session_queue();
    let (video_queue, video_inbox) = session_queue();
    let web = WebServer::bind(
        trp.web.address,
        WebSetup {
            tls,
            psk,
            // Embedded at build time; placeholder if it was not built.
            site: pilot_site::site(),
            control: control_queue,
            video: video_queue,
            clock: Arc::clone(&clock),
        },
        trp.web_server(),
    )
    .context("[trp.web] address")?;
    let address = web.local_addr();
    if !pilot_site::EMBEDDED {
        tracing::warn!(
            "pilot page not embedded in this binary (scripts/build-pilot-web.sh): \
             the browser gets a placeholder page"
        );
    }
    let mut handles = vec![web.spawn()?];
    handles.push(
        TrpControlServer::new(
            TrpControlSetup {
                address,
                inbox: control_inbox,
                commands,
                events,
                arbiter,
                ids,
                clock: Arc::clone(&clock),
            },
            trp.session(),
        )
        .spawn()?,
    );
    // Without a camera, the video inbox is dropped: video sessions are
    // refused with `Goodbye(Shutdown)`.
    if let Some(camera) = camera {
        handles.push(
            TrpVideoServer::new(
                TrpVideoSetup {
                    address,
                    inbox: video_inbox,
                    camera,
                    capture,
                    max_frame_rate: trp.max_frame_rate,
                    clock,
                },
                trp.session(),
            )
            .spawn()?,
        );
    }
    Ok(handles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use terrarover_core::ports::PortError;
    use terrarover_core::units::Timestamp;

    #[derive(Default)]
    struct CountingStop(AtomicU32);

    impl EmergencyStop for CountingStop {
        fn cut_all(&self) -> Result<(), PortError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[derive(Default)]
    struct HandClock(AtomicU64);

    impl HandClock {
        fn set_ms(&self, ms: u64) {
            self.0.store(ms, Ordering::SeqCst);
        }
    }

    impl Clock for HandClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_elapsed(Duration::from_millis(self.0.load(Ordering::SeqCst)))
        }
    }

    struct Fixture {
        supervisor: Supervisor,
        clock: Arc<HandClock>,
        stop: Arc<CountingStop>,
        heartbeat: Arc<Heartbeat>,
        trip_flag: Arc<TripFlag>,
        commands: Receiver<Request>,
    }

    fn fixture(queue: usize) -> Fixture {
        let clock = Arc::new(HandClock::default());
        let stop = Arc::new(CountingStop::default());
        let heartbeat = Arc::new(Heartbeat::new());
        let trip_flag = Arc::new(TripFlag::new());
        let (tx, commands) = sync_channel(queue);
        let supervisor = Supervisor::new(
            LoopWatchdog::new(Duration::from_millis(250)),
            Arc::clone(&heartbeat),
            Arc::clone(&trip_flag),
            Arc::clone(&stop) as Arc<dyn EmergencyStop>,
            tx,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        Fixture {
            supervisor,
            clock,
            stop,
            heartbeat,
            trip_flag,
            commands,
        }
    }

    #[test]
    fn no_check_before_the_first_beat() {
        let mut f = fixture(4);
        f.clock.set_ms(10_000);
        assert_eq!(f.supervisor.check(), SupervisorStatus::Healthy);
        assert_eq!(f.stop.0.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stall_raises_the_flag_cuts_and_notifies_once() {
        let mut f = fixture(4);
        f.heartbeat
            .beat(Timestamp::from_elapsed(Duration::from_millis(1_000)));
        f.clock.set_ms(1_250);
        assert_eq!(f.supervisor.check(), SupervisorStatus::Healthy);
        f.clock.set_ms(1_251);
        assert_eq!(f.supervisor.check(), SupervisorStatus::Tripped);
        assert!(f.trip_flag.is_raised());
        assert_eq!(f.stop.0.load(Ordering::SeqCst), 1);
        // Repeated cut-off while the flag stays raised, no second notification.
        assert_eq!(f.supervisor.check(), SupervisorStatus::Holding);
        assert_eq!(f.supervisor.check(), SupervisorStatus::Holding);
        assert_eq!(f.stop.0.load(Ordering::SeqCst), 3);
        assert_eq!(
            f.commands
                .try_iter()
                .map(|request| request.command)
                .collect::<Vec<_>>(),
            [Command::WatchdogTripped]
        );
        // Flag lowered by the runtime after Resume, loop beating again.
        f.trip_flag.clear();
        f.heartbeat
            .beat(Timestamp::from_elapsed(Duration::from_millis(1_300)));
        f.clock.set_ms(1_350);
        assert_eq!(f.supervisor.check(), SupervisorStatus::Healthy);
        assert_eq!(f.stop.0.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn notification_is_retried_while_the_queue_is_full() {
        let mut f = fixture(1);
        f.supervisor
            .commands
            .try_send(Command::Stop.into())
            .unwrap();
        f.heartbeat.beat(Timestamp::default());
        f.clock.set_ms(1_000);
        assert_eq!(f.supervisor.check(), SupervisorStatus::Tripped);
        assert_eq!(f.commands.try_recv(), Ok(Command::Stop.into()));
        assert_eq!(f.supervisor.check(), SupervisorStatus::Holding);
        assert_eq!(f.commands.try_recv(), Ok(Command::WatchdogTripped.into()));
        assert_eq!(f.supervisor.check(), SupervisorStatus::Holding);
        assert!(f.commands.try_recv().is_err());
    }

    #[test]
    fn worker_is_stopped_and_joined() {
        let worker = Worker::spawn("test-worker", |stop| {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .unwrap();
        worker.join().unwrap();
        let worker = Worker::spawn("test-panic", |_| panic!("boom")).unwrap();
        assert!(worker.join().is_err());
    }

    #[test]
    fn cut_off_guard_cuts_on_drop() {
        let stop = Arc::new(CountingStop::default());
        drop(CutOffGuard(Arc::clone(&stop) as Arc<dyn EmergencyStop>));
        assert_eq!(stop.0.load(Ordering::SeqCst), 1);
    }
}
