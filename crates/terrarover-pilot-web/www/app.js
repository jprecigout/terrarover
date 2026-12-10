// Pilot page of TerraRover (ADR 0015 § 1, § 5, step 7 of its plan).
//
// This script owns the browser side only: WebSockets, timers, keyboard,
// gamepad, touch joystick, canvas and the page. Every protocol rule (Noise
// handshake, frame numbers, heartbeat, drive repetition, link watchdog,
// acknowledgement labels, reconnection and takeover decisions) lives in the
// WebAssembly module (`terrarover-pilot-web`: `ControlLink`, `VideoLink`,
// `Reconnect`). What stays here is the browser: sockets, timers, inputs
// (priority touch > gamepad > keyboard), drawing, and the hidden-page rule.
//
// One loop, every POLL_MS: read the controls, hand them to the control link,
// let both links advance their timers, send what they queued and display
// what they report.

import init, { ControlLink, Reconnect, VideoLink, isValidKey } from './terrarover_pilot_web.js';

/** Period of the main loop (ms): drive input, timers, sending. */
const POLL_MS = 20;
/** localStorage entry of the key ("Se souvenir sur cet appareil"). */
const STORAGE_KEY = 'terrarover.psk';
/** Video reconnection delay while the control session is open (ms). */
const VIDEO_RETRY_MS = 2000;
/** Gamepad stick dead zone (fraction of full travel). */
const DEADZONE = 0.15;
/** Smallest delay between two head orders while a slider moves (ms). */
const HEAD_THROTTLE_MS = 150;
/** Journal length. */
const LOG_LENGTH = 30;

const $ = (id) => document.getElementById(id);
const now = () => performance.now();

// ---------------------------------------------------------------------------
// French texts of the stable labels sent by the WebAssembly module.

const MODES = {
  'manual': 'Manuel',
  'obstacle-avoidance': "Évitement d'obstacles",
  'line-following': 'Suivi de ligne',
  'light-following': 'Suivi de lumière',
};
const HALT_CAUSES = {
  'emergency-stop': "arrêt d'urgence",
  'fault': 'défaut matériel',
  'battery-critical': 'batterie critique',
  'loop-stalled': 'boucle de contrôle bloquée',
  'other': 'cause inconnue',
};
const ORDERS = {
  'stop': 'Stop',
  'set-mode': 'Changement de mode',
  'point-head': 'Orientation de la tête',
  'set-buzzer': 'Klaxon',
  'set-leds': 'LED',
  'emergency-stop': "Arrêt d'urgence",
  'resume': 'Reprise',
};
const REFUSALS = {
  'queue-full': 'file de commandes pleine',
  'invalid-value': 'valeur refusée',
  'unsupported': 'non pris en charge',
};
const REJECTIONS = {
  'not-allowed-in-state': 'interdit dans cet état',
  'head-busy': 'la tête est utilisée par le mode en cours',
  'halt-cause-active': "la cause de l'arrêt est toujours là",
  'other': 'refusé par le rover',
};
const TRIPS = {
  'command-timeout': 'plus de commande de conduite : arrêt',
  'link-timeout': 'lien perdu : arrêt',
  'loop-stalled': 'boucle de contrôle bloquée',
  'battery-critical': 'batterie critique',
  'other': 'règle de sûreté',
};
const GOODBYES = {
  'unsupported-version': 'version du protocole incompatible',
  'busy': 'un autre appareil pilote déjà le rover',
  'replaced': 'un autre appareil a pris la main',
  'link-timeout': 'lien expiré',
  'protocol-error': 'erreur de protocole',
  'shutdown': 'le rover s’arrête',
  'client-request': 'session terminée',
};

/** French text of a state label (`idle`, `active:<mode>`, `halted:<cause>`…). */
function stateText(label) {
  const [kind, detail] = label.split(':');
  switch (kind) {
    case 'booting': return 'Démarrage';
    case 'idle': return "À l'arrêt";
    case 'active': return MODES[detail] ?? 'Actif';
    case 'halted': return `Arrêté (${HALT_CAUSES[detail] ?? 'cause inconnue'})`;
    case 'shutting-down': return 'Extinction';
    default: return 'État inconnu';
  }
}

// ---------------------------------------------------------------------------
// Page helpers.

function log(text, kind = '') {
  const list = $('log');
  const item = document.createElement('li');
  item.textContent = `${new Date().toLocaleTimeString()} — ${text}`;
  if (kind) item.className = kind;
  list.prepend(item);
  while (list.children.length > LOG_LENGTH) list.lastElementChild.remove();
}

function setLink(kind, text) {
  const pill = $('link');
  pill.className = `pill pill-${kind}`;
  pill.textContent = text;
}

function setState(label) {
  const pill = $('state');
  pill.textContent = label ? stateText(label) : 'État inconnu';
  pill.className = label && label.startsWith('halted') ? 'pill pill-bad' : 'pill';
  // Reflect the active mode in the selector without sending an order.
  if (label && label.startsWith('active:')) $('mode').value = label.slice('active:'.length);
}

function setVideoStatus(text) {
  const status = $('video-status');
  status.hidden = !text;
  status.textContent = text ?? '';
}

/** Enables the controls that need an open control session. */
function setControlsEnabled(enabled) {
  for (const element of document.querySelectorAll('.cockpit button, .cockpit select, .cockpit input')) {
    if (element.id !== 'power') element.disabled = !enabled;
  }
}

function showKeyPanel(message) {
  $('key-panel').hidden = false;
  $('key-error').hidden = !message;
  $('key-error').textContent = message ?? '';
  $('key-input').focus();
}

function showBusyPanel(text) {
  $('busy-text').textContent = text;
  $('busy-panel').hidden = false;
}

// localStorage may be unavailable (private mode, storage disabled): the key is
// then only kept for this page.
function loadKey() {
  try { return localStorage.getItem(STORAGE_KEY); } catch { return null; }
}
function saveKey(key) {
  try { localStorage.setItem(STORAGE_KEY, key); } catch { /* not remembered */ }
}
function forgetKey() {
  try { localStorage.removeItem(STORAGE_KEY); } catch { /* nothing stored */ }
}

// ---------------------------------------------------------------------------
// One TRP session: a WebSocket and its link (ControlLink or VideoLink).

class Session {
  /**
   * @param {string} path `/trp/control` or `/trp/video`.
   * @param {ControlLink|VideoLink} link Link whose first message is queued.
   * @param {{onUpdate: Function, onEnd: Function, onImage?: Function}} handlers
   */
  constructor(path, link, handlers) {
    this.link = link;
    this.handlers = handlers;
    this.everOpen = false;
    this.ended = false;
    /** Last update that explains an end (closed, link-lost, failed). */
    this.endReason = null;
    // May throw (blocked URL): the caller frees the link and reports it.
    this.ws = new WebSocket(`wss://${location.host}${path}`);
    this.ws.binaryType = 'arraybuffer';
    // The first handshake message waits in the link until the socket opens.
    this.ws.onopen = () => this.flush();
    this.ws.onmessage = (event) => {
      if (this.ended || !(event.data instanceof ArrayBuffer)) return;
      this.link.receive(new Uint8Array(event.data), now());
      this.afterCall();
    };
    this.ws.onclose = () => this.end('socket');
  }

  /** Sends what the link queued (only once the socket is open). */
  flush() {
    if (this.ended && !this.link) return;
    if (this.ws.readyState !== WebSocket.OPEN) return;
    for (let message = this.link.takeOutgoing(); message !== undefined;
      message = this.link.takeOutgoing()) {
      this.ws.send(message);
    }
  }

  /** To call after any method of the link: send, display, notice the end. */
  afterCall() {
    if (this.ended) return;
    this.flush();
    for (const update of JSON.parse(this.link.takeUpdates())) {
      if (update.kind === 'opened') this.everOpen = true;
      if (['closed', 'link-lost', 'failed'].includes(update.kind)) this.endReason = update;
      this.handlers.onUpdate(update);
    }
    if (this.handlers.onImage) {
      const image = this.link.takeImage();
      if (image !== undefined) this.handlers.onImage(image);
    }
    if (this.link.isClosed) this.end('link');
  }

  /** Advances the timers of the link. */
  tick(time) {
    if (this.ended) return;
    this.link.poll(time);
    this.afterCall();
  }

  /** Orderly close initiated by the page (Goodbye, then socket close). */
  close() {
    if (this.ended) return;
    this.link.goodbye();
    this.end('local');
  }

  end(origin) {
    if (this.ended) return;
    this.ended = true;
    this.flush();
    // Closing after send: the browser sends queued data before the close frame.
    try { this.ws.close(); } catch { /* already closed */ }
    const reason = this.endReason;
    this.link.free();
    this.link = null;
    this.handlers.onEnd({ origin, everOpen: this.everOpen, reason });
  }
}

/** Name of why a session ended: a goodbye reason, `link-lost`, `failed`… */
function endName(info) {
  if (info.origin === 'local') return 'local';
  if (!info.reason) return 'socket';
  return info.reason.kind === 'closed' ? info.reason.reason : info.reason.kind;
}

// ---------------------------------------------------------------------------
// Application state.

const app = {
  /** Key in base64, kept in memory for reconnections. */
  key: null,
  /** Store the key once a session has opened with it. */
  remember: false,
  /** @type {Session|null} */
  control: null,
  /** @type {Session|null} */
  video: null,
  /** Reconnection policy of the current key (`Reconnect`, Rust). */
  policy: null,
  /** Closed because the page is hidden; reconnect when it is shown. */
  suspended: false,
  /** The rover has no camera: stop trying. */
  noCamera: false,
  retryTimer: 0,
  videoTimer: 0,
};

function clearRetry() {
  clearTimeout(app.retryTimer);
  app.retryTimer = 0;
}

/** Opens the control session (`takeover`: replace another pilot). */
function connect(takeover) {
  clearRetry();
  if (!app.key || app.control) return;
  let link;
  try {
    link = new ControlLink(app.key, takeover, now());
  } catch (error) {
    showKeyPanel(`Clé invalide (${error.message}).`);
    return;
  }
  setLink('wait', 'Connexion…');
  try {
    app.control = new Session('/trp/control', link, {
      onUpdate: onControlUpdate,
      onEnd: onControlEnd,
    });
  } catch (error) {
    link.free();
    setLink('bad', 'Échec');
    log(`Connexion impossible : ${error.message}.`, 'bad');
  }
}

/** Uses a new key: fresh reconnection policy. */
function useKey(key) {
  if (app.policy) app.policy.free();
  app.policy = new Reconnect();
  app.key = key;
}

/** Connects again; the policy says whether to replace our own ghost. */
function reconnect() {
  connect(app.policy.takeover(now()));
}

function scheduleRetry(delay) {
  clearRetry();
  setLink('bad', `Lien perdu — nouvel essai dans ${Math.round(delay / 1000)} s`);
  app.retryTimer = setTimeout(reconnect, delay);
}

function onControlUpdate(update) {
  switch (update.kind) {
    case 'opened':
      setLink('on', 'Connecté');
      $('key-panel').hidden = true;
      $('busy-panel').hidden = true;
      app.policy.opened(update.link_timeout_ms);
      // The rover may have restarted with a camera since the last session.
      app.noCamera = false;
      if (app.remember) {
        saveKey(app.key);
        app.remember = false;
      }
      setControlsEnabled(true);
      log('Session de pilotage ouverte.', 'good');
      startVideo();
      break;
    case 'pong':
      $('rtt').textContent = `${update.rtt_ms} ms`;
      setState(update.state);
      break;
    case 'state-changed':
      setState(update.to);
      log(`État : ${stateText(update.to)}.`);
      break;
    case 'telemetry':
      showTelemetry(update);
      break;
    case 'ack':
      if (update.refusal) {
        log(`${ORDERS[update.order] ?? 'Ordre'} refusé : ${REFUSALS[update.refusal] ?? update.refusal}.`, 'bad');
      }
      break;
    case 'outcome':
      if (update.rejection) {
        log(`${ORDERS[update.order] ?? 'Ordre'} rejeté : ${REJECTIONS[update.rejection] ?? update.rejection}.`, 'bad');
      } else if (['emergency-stop', 'resume', 'set-mode', 'stop'].includes(update.order)) {
        log(`${ORDERS[update.order]} : accepté.`, 'good');
      }
      break;
    case 'safety-tripped':
      log(`Sûreté : ${TRIPS[update.trip] ?? update.trip}.`, 'bad');
      break;
    case 'battery-low':
      log(`Batterie faible : ${(update.battery_mv / 1000).toFixed(2)} V.`, 'bad');
      break;
    case 'closed':
      log(`Session fermée : ${GOODBYES[update.reason] ?? update.reason}.`, 'bad');
      break;
    case 'link-lost':
      log('Lien perdu : plus de réponse du rover.', 'bad');
      break;
    case 'failed':
      console.warn('TRP control session failed:', update.error);
      break;
    default:
      break;
  }
}

function onControlEnd(info) {
  app.control = null;
  stopVideo();
  setControlsEnabled(false);
  setState(null);
  $('rtt').textContent = '';
  const next = JSON.parse(app.policy.ended(endName(info), info.everOpen, now()));
  if (app.suspended) {
    setLink('off', 'En pause (page masquée)');
    return;
  }
  switch (next.action) {
    case 'busy':
      setLink('off', 'Occupé');
      showBusyPanel('Un autre appareil pilote déjà le rover.');
      break;
    case 'replaced':
      setLink('off', 'Remplacé');
      showBusyPanel('Un autre appareil a pris la main sur le rover.');
      break;
    case 'incompatible':
      setLink('bad', 'Incompatible');
      log('Version du protocole incompatible : mettez à jour le rover ou rechargez la page.', 'bad');
      break;
    case 'ask-key':
      // Never opened with this key: wrong key, untrusted certificate or
      // rover unreachable (the rover closes without a word).
      setLink('bad', 'Échec');
      showKeyPanel(
        'Connexion refusée : vérifiez la clé. Après un échec, le rover impose une '
        + 'attente de quelques secondes avant un nouvel essai.',
      );
      break;
    case 'retry':
      scheduleRetry(next.delay_ms);
      break;
    default:
      setLink('off', 'Déconnecté');
      break;
  }
}

function showTelemetry(t) {
  setState(t.state);
  $('t-battery').textContent = t.battery_mv == null ? '—' : `${(t.battery_mv / 1000).toFixed(2)} V`;
  $('t-range').textContent = t.range === 'measured'
    ? `${(t.range_mm / 10).toFixed(1)} cm`
    : (t.range === 'no-echo' ? 'rien à portée' : '—');
  $('t-line').textContent = t.line ? t.line.map((seen) => (seen ? '●' : '○')).join(' ') : '—';
  $('t-power').textContent = `${Math.round(t.left / 10)} % / ${Math.round(t.right / 10)} %`;
}

// ---------------------------------------------------------------------------
// Video.

function startVideo() {
  clearTimeout(app.videoTimer);
  app.videoTimer = 0;
  if (app.video || app.noCamera || !app.control || app.suspended) return;
  let link;
  try {
    // The pilot takes the video over from any other viewer.
    link = new VideoLink(app.key, true, now());
  } catch (error) {
    console.warn('video link:', error);
    return;
  }
  setVideoStatus('Vidéo : connexion…');
  try {
    app.video = new Session('/trp/video', link, {
      onUpdate: (update) => {
        if (update.kind === 'opened') setVideoStatus('Vidéo : en attente d’images…');
        if (update.kind === 'failed') console.warn('TRP video session failed:', update.error);
      },
      onImage: drawImage,
      onEnd: onVideoEnd,
    });
  } catch (error) {
    link.free();
    setVideoStatus('Vidéo indisponible');
    console.warn('video socket:', error);
  }
}

function stopVideo() {
  clearTimeout(app.videoTimer);
  app.videoTimer = 0;
  if (app.video) app.video.close();
}

function onVideoEnd(info) {
  app.video = null;
  const name = endName(info);
  if (name === 'shutdown' && info.everOpen === false) {
    // Refused at once: the rover runs without a camera (ADR 0015, note 35).
    app.noCamera = true;
    setVideoStatus('Pas de caméra sur le rover');
    return;
  }
  setVideoStatus('Vidéo indisponible');
  if (name !== 'local' && app.control && !app.suspended) {
    app.videoTimer = setTimeout(startVideo, VIDEO_RETRY_MS);
  }
}

// Only the latest image is decoded: if images arrive faster than they decode,
// the intermediate ones are skipped (same rule as the rover, ADR 0015 § 8).
let decoding = false;
let nextImage = null;
/** An undecodable image is reported once, not 15 times a second. */
let decodeErrorReported = false;

function drawImage(bytes) {
  nextImage = bytes;
  if (!decoding) decodeImages();
}

async function decodeImages() {
  decoding = true;
  const canvas = $('video');
  const context = canvas.getContext('2d');
  while (nextImage) {
    const bytes = nextImage;
    nextImage = null;
    try {
      const bitmap = await createImageBitmap(new Blob([bytes], { type: 'image/jpeg' }));
      if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
        canvas.width = bitmap.width;
        canvas.height = bitmap.height;
      }
      context.drawImage(bitmap, 0, 0);
      bitmap.close();
      setVideoStatus(null);
    } catch (error) {
      if (!decodeErrorReported) {
        decodeErrorReported = true;
        console.warn('undecodable image (further ones not reported):', error);
      }
    }
  }
  decoding = false;
}

// ---------------------------------------------------------------------------
// Controls: keyboard, gamepad, touch joystick.

/** Drive directions held on the keyboard. */
const held = new Set();
const DRIVE_KEYS = {
  KeyW: 'up', ArrowUp: 'up',
  KeyS: 'down', ArrowDown: 'down',
  KeyA: 'left', ArrowLeft: 'left',
  KeyD: 'right', ArrowRight: 'right',
};

/** Touch joystick position, each axis in -1..1 (screen axes), or null. */
let touch = null;
/** Gamepad buttons pressed at the previous poll (edge detection). */
let padButtons = [];

/** Keys typed into a text field are not driving orders. */
function isTyping(target) {
  return target instanceof HTMLInputElement && (target.type === 'password' || target.type === 'text');
}

function firstGamepad() {
  const pads = navigator.getGamepads ? navigator.getGamepads() : [];
  for (const pad of pads) if (pad && pad.connected) return pad;
  return null;
}

/** Applies the dead zone and rescales the rest to 0..1. */
function deadzone(value) {
  const magnitude = Math.abs(value);
  return magnitude <= DEADZONE ? 0 : Math.sign(value) * (magnitude - DEADZONE) / (1 - DEADZONE);
}

const clamp = (value) => Math.max(-1, Math.min(1, value));

/**
 * Current drive order in thousandths: [throttle, turn]. Positive turn is
 * counter-clockwise (left), like the protocol. Priority: touch, gamepad,
 * keyboard.
 */
function readDrive(pad) {
  let throttle = 0;
  let turn = 0;
  // Some browsers report the last, frozen state of a gamepad while the
  // window has no focus: a stick left pushed would then be repeated forever.
  // Same rule as the keyboard (cleared on blur).
  const usable = pad && document.hasFocus();
  const x = usable ? deadzone(pad.axes[0] ?? 0) : 0;
  const y = usable ? deadzone(pad.axes[1] ?? 0) : 0;
  if (touch) {
    throttle = -touch.y;
    turn = -touch.x;
  } else if (x !== 0 || y !== 0) {
    throttle = -y;
    turn = -x;
  } else {
    throttle = (held.has('up') ? 1 : 0) - (held.has('down') ? 1 : 0);
    turn = (held.has('left') ? 1 : 0) - (held.has('right') ? 1 : 0);
  }
  const max = Number($('power').value) * 10;
  return [Math.round(clamp(throttle) * max), Math.round(clamp(turn) * max)];
}

/** Gamepad buttons (standard mapping): B = Stop, Y = emergency stop. */
function pollGamepadButtons(pad) {
  const pressed = pad ? pad.buttons.map((button) => button.pressed) : [];
  const edge = (index) => pressed[index] && !padButtons[index];
  if (edge(3)) emergencyStop();
  else if (edge(1)) order((link) => link.stop());
  padButtons = pressed;
}

function setupKeyboard() {
  addEventListener('keydown', (event) => {
    if (isTyping(event.target)) return;
    if (event.code === 'Escape') {
      event.preventDefault();
      // One emergency stop per press, not one per auto-repeat.
      if (!event.repeat) emergencyStop();
      return;
    }
    if (event.code === 'Space') {
      event.preventDefault();
      if (!event.repeat) order((link) => link.stop());
      return;
    }
    const direction = DRIVE_KEYS[event.code];
    if (direction) {
      event.preventDefault();
      held.add(direction);
    }
  });
  addEventListener('keyup', (event) => {
    const direction = DRIVE_KEYS[event.code];
    if (direction) held.delete(direction);
  });
  // A key released while the window had no focus never sends keyup.
  addEventListener('blur', () => held.clear());
}

function setupJoystick() {
  const pad = $('pad');
  const knob = $('knob');
  const move = (event) => {
    const rect = pad.getBoundingClientRect();
    const radius = rect.width / 2;
    let x = (event.clientX - rect.left - radius) / radius;
    let y = (event.clientY - rect.top - radius) / radius;
    const length = Math.hypot(x, y);
    if (length > 1) {
      x /= length;
      y /= length;
    }
    touch = { x, y };
    // The knob travels 60 % of the radius (it is drawn inside the pad).
    knob.style.transform = `translate(${x * radius * 0.6}px, ${y * radius * 0.6}px)`;
  };
  const release = () => {
    touch = null;
    knob.style.transform = '';
  };
  pad.addEventListener('pointerdown', (event) => {
    pad.setPointerCapture(event.pointerId);
    move(event);
  });
  pad.addEventListener('pointermove', (event) => {
    if (touch) move(event);
  });
  for (const name of ['pointerup', 'pointercancel', 'lostpointercapture']) {
    pad.addEventListener(name, release);
  }
}

/** Sends a discrete order if the control session is open. */
function order(send) {
  const session = app.control;
  if (!session || !session.link || !session.link.isOpen) {
    log('Rover non connecté : ordre non envoyé.', 'bad');
    return;
  }
  try {
    send(session.link);
  } catch (error) {
    log(`Ordre non envoyé : ${error.message}.`, 'bad');
  }
  session.afterCall();
}

function emergencyStop() {
  order((link) => link.emergencyStop());
}

function setupButtons() {
  // pointerdown rather than click: the order leaves as soon as the finger
  // touches the button.
  $('estop').addEventListener('pointerdown', (event) => {
    event.preventDefault();
    emergencyStop();
  });
  // Keyboard activation of the focused button (Enter).
  $('estop').addEventListener('click', (event) => {
    if (event.detail === 0) emergencyStop();
  });
  $('stop').addEventListener('click', () => order((link) => link.stop()));
  $('resume').addEventListener('click', () => order((link) => link.resume()));
  $('mode').addEventListener('change', (event) => order((link) => link.setMode(event.target.value)));

  // Head: pan slider to the right = head to the right = negative pan.
  let lastHead = 0;
  const sendHead = () => {
    lastHead = now();
    order((link) => link.pointHead(-Number($('pan').value), Number($('tilt').value)));
  };
  for (const id of ['pan', 'tilt']) {
    $(id).addEventListener('input', () => {
      if (now() - lastHead >= HEAD_THROTTLE_MS) sendHead();
    });
    $(id).addEventListener('change', sendHead);
  }
  $('center').addEventListener('click', () => {
    $('pan').value = 0;
    $('tilt').value = 0;
    sendHead();
  });

  const buzzer = $('buzzer');
  let buzzing = false;
  const buzz = (on) => {
    if (buzzing === on) return;
    buzzing = on;
    buzzer.classList.toggle('held', on);
    order((link) => link.setBuzzer(on));
  };
  buzzer.addEventListener('pointerdown', () => buzz(true));
  for (const name of ['pointerup', 'pointerleave', 'pointercancel']) {
    buzzer.addEventListener(name, () => buzz(false));
  }

  const leds = (hex) => {
    const value = parseInt(hex.slice(1), 16);
    order((link) => link.setLeds((value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff));
  };
  $('leds').addEventListener('change', (event) => leds(event.target.value));
  $('leds-off').addEventListener('click', () => {
    $('leds').value = '#000000';
    leds('#000000');
  });

  $('power').addEventListener('input', (event) => {
    $('power-out').textContent = `${event.target.value} %`;
  });

  $('key-form').addEventListener('submit', (event) => {
    event.preventDefault();
    const input = $('key-input');
    const key = input.value.trim();
    if (!isValidKey(key)) {
      showKeyPanel('Clé invalide : 44 caractères en base64 attendus.');
      return;
    }
    input.value = '';
    useKey(key);
    app.remember = $('key-remember').checked;
    $('key-panel').hidden = true;
    connect(false);
  });
  $('key-forget').addEventListener('click', () => {
    forgetKey();
    log('Clé enregistrée oubliée sur cet appareil.');
  });
  $('takeover').addEventListener('click', () => {
    $('busy-panel').hidden = true;
    connect(true);
  });
  $('busy-cancel').addEventListener('click', () => {
    $('busy-panel').hidden = true;
  });
}

// ---------------------------------------------------------------------------
// Hidden page: background timers are throttled (≥ 1 s), so the page stops
// the rover and closes its sessions, then reconnects when shown again
// (ADR 0015 § 5).

function suspend() {
  held.clear();
  touch = null;
  if (app.suspended) return;
  if (app.control) {
    app.suspended = true;
    const link = app.control.link;
    if (link && link.isOpen) {
      try { link.stop(); } catch { /* closing anyway */ }
    }
    app.control.close();
  } else if (app.retryTimer) {
    clearRetry();
    app.suspended = true;
  }
}

function wake() {
  if (!app.suspended) return;
  app.suspended = false;
  setLink('wait', 'Reconnexion…');
  // No takeover after an orderly end (Goodbye sent when hidden): another
  // device that started piloting meanwhile gets to keep the rover.
  reconnect();
}

// ---------------------------------------------------------------------------
// Start.

function loop() {
  const time = now();
  const pad = firstGamepad();
  const session = app.control;
  if (session && session.link && session.link.isOpen) {
    const [throttle, turn] = readDrive(pad);
    try {
      session.link.drive(throttle, turn, time);
    } catch (error) {
      console.warn('drive:', error);
    }
  }
  if (session) session.tick(time);
  if (app.video) app.video.tick(time);
  pollGamepadButtons(pad);
}

async function main() {
  setControlsEnabled(false);
  setupKeyboard();
  setupJoystick();
  setupButtons();
  document.addEventListener('visibilitychange', () => (document.hidden ? suspend() : wake()));
  addEventListener('pagehide', suspend);
  addEventListener('pageshow', (event) => {
    if (event.persisted) wake();
  });
  try {
    await init();
  } catch (error) {
    showKeyPanel(`Le module WebAssembly n'a pas pu être chargé (${error.message}).`);
    return;
  }
  setInterval(loop, POLL_MS);
  const stored = loadKey();
  if (stored && isValidKey(stored)) {
    useKey(stored.trim());
    connect(false);
  } else {
    showKeyPanel();
  }
}

main();
