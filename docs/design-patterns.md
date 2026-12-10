# Design patterns de TerraRover

Chaque pattern de ce document est **nommé dans le doc-comment** du type concerné
(ex. `/// Strategy pattern: ...`). Ajouter un pattern au code sans mettre à jour ce fichier rend
le travail incomplet (`CLAUDE.md`). Un pattern n'est retenu que s'il simplifie le code.

**État d'implémentation** : tous les patterns de ce document sont en place dans le code, aux
chemins indiqués ci-dessous (`terrarover-core`, `terrarover-sim`, `terrarover-hardware`,
`terrarover-remote`, `terrarover-pilot-web` et le binaire `terrarover`).

| Pattern | Module | En une phrase |
|---|---|---|
| [Ports & Adapters](#1-ports--adapters-architecture-hexagonale) | tout le workspace | Le cœur ne voit que des traits. |
| [Adapter](#2-adapter) | `terrarover_sim::{actuators, sensors, camera}`, `terrarover_hardware::{drivetrain, servo, analog, ultrasonic, line, buzzer, leds, emergency, camera}`, `terrarover_remote::freenove::{protocol, command_server, video_server}`, `terrarover_remote::web::WebServer`, `terrarover_remote::trp::{TrpControlServer, TrpVideoServer}` | Traduire un matériel ou un protocole vers un port. |
| [Strategy](#3-strategy) | `terrarover_core::modes::{manual, obstacle, line, light}` | Un mode de conduite = un objet interchangeable. |
| [Factory](#3-bis-factory-fabrique-simple) | `terrarover_core::modes::create` | Un `ModeKind` → la stratégie configurée. |
| [State](#4-state) | `terrarover_core::state`, `terrarover_remote::arbiter::RemoteArbiter`, `terrarover_pilot_web::{connection::Connection, control}` | Cycle de vie du rover par `enum` et transition pure ; protocole autorisé à piloter ; session et flux de conduite du navigateur. |
| [Command](#5-command) | `terrarover_core::command` | Les ordres sont des données. |
| [Observer](#6-observer) | `terrarover_core::event` (+ `event::indicator`), `terrarover_sim::observer`, `terrarover::observers` | Diffuser les événements sans couplage. |
| [Facade](#7-facade) | `terrarover_core::rover`, `terrarover::runtime::Runtime`, `terrarover_pilot_web::bindings` | `Rover` : deux méthodes pour tout piloter ; `Runtime` : trois pour faire tourner les threads ; `ControlLink`/`VideoLink`/`Reconnect` : le protocole vu du JavaScript. |
| [Builder](#8-builder) | `terrarover_sim::world::SimWorldBuilder`, `terrarover_hardware::builder::HardwareBuilder` | Construire un ensemble cohérent d'adaptateurs. |
| [Newtype](#9-newtype) | `terrarover_core::units`, `terrarover_core::command::RequestId`, `terrarover_hardware::{chips, drivetrain::Duty, config::GpioLine}`, `terrarover_trp::{wire::{Permille, HeadDegrees, VersionRange}, crypto::Psk}`, `terrarover_pilot_web::time::Millis` | Unités, grandeurs matérielles et identifiants typés. |
| [RAII](#10-raii) | `terrarover_core::rover`, `terrarover_core::event::indicator`, `terrarover_hardware::{drivetrain, camera, buzzer, leds, gpio}`, `terrarover_remote::freenove::ServerHandle`, `terrarover::runtime::{Runtime, CutOffGuard}`, `terrarover::sim::ClockPump`, `terrarover_trp::crypto::Psk`, `terrarover_remote::{camera::CameraUse, arbiter::TrpLease, web::Occupied, trp::SessionGuard}` | Libérer = mettre en sécurité, arrêter = joindre, effacer un secret. |
| [Proxy](#11-proxy-bus-i²c-partagé) | `terrarover_hardware::bus::SharedI2c` | Un bus I²C partagé, une transaction à la fois. |
| [Typestate](#12-typestate-session-trp) | `terrarover_trp::session` | Une session TRP ne peut envoyer d'ordre qu'après poignée de main et `Hello`. |

---

## 1. Ports & Adapters (architecture hexagonale)

- **Où** : découpage du workspace ; ports dans `terrarover_core::ports`.
- **Pourquoi** : tester tout le comportement sur PC, changer de carte ou de bibliothèque d'accès
  matériel sans toucher au cœur (ADR 0001).
- **Alternatives écartées** : architecture en couches classique (le domaine finit par dépendre
  du matériel) ; un « HAL » unique en `struct` concrète (non simulable).

```mermaid
flowchart LR
    A["Adaptateur entrant<br/>FreenoveRemoteServer"] -->|Command| C["Cœur<br/>Rover"]
    C -->|"trait Drivetrain"| P["Port"]
    H["PcaDrivetrain"] -.->|implémente| P
    S["SimDrivetrain"] -.->|implémente| P
```

## 2. Adapter

- **Où** :
  - `terrarover_hardware::drivetrain::PcaDrivetrain`, `servo::PcaServo`, `analog::{AdcBattery, AdcLightSensor}`,
    `ultrasonic::HcSr04`, `line::IrLineSensor`, `buzzer::GpioBuzzer`, `leds::SpiWs2812`,
    `camera::RpicamCamera`, `emergency::PcaEmergencyStop` (implémentés) ; ils sont génériques sur
    les traits `embedded-hal` (`I2c`, `SpiDevice`, `InputPin`, `OutputPin`) ou sur le trait interne
    `ultrasonic::EchoPins`, ce qui permet de tester leur logique avec `embedded-hal-mock` ou un
    faux local ; les implémentations Linux de ces traits sont `linux_embedded_hal::{I2cdev,
    SpidevDevice}` et `terrarover_hardware::gpio::{CdevInput, CdevOutput, CdevEchoPins}`
    (`gpiocdev`, feature `linux`) ;
  - `terrarover_sim::actuators::{SimDrivetrain, SimServo, SimEmergencyStop, SimBuzzer, SimLedStrip}`,
    `terrarover_sim::sensors::{SimDistanceSensor, SimLineSensor, SimLightSensor, SimBatteryMonitor}`,
    `terrarover_sim::camera::SimCamera`, `terrarover_sim::clock::ManualClock` (port `Clock`
    sur un compteur avancé à la main par les tests) (implémentés) ; `SimDrivetrain` reproduit le cache de
    canaux de `PcaDrivetrain` et le refus d'écriture sous `TripFlag`, ce qui permet de tester la
    chaîne d'arrêt sur PC ;
  - `terrarover_remote::trp::{TrpControlServer, TrpVideoServer}` (implémentés) : adaptateurs des
    sessions TRP ; `trp::convert` traduit les types du fil (`terrarover_trp::wire`) en `Command`
    et les `RoverEvent` en messages, sans que le cœur ni le crate de protocole se connaissent ;
    les décisions de la session de commande (`ControlLogic`) sont séparées des E/S et testées
    avec de simples horodatages ;
  - `terrarover_remote::web::WebServer` (implémenté) : adaptateur d'entrée qui transforme des
    connexions TLS en sessions TRP authentifiées (page de pilotage, WebSocket, poignée de main
    Noise et `Hello`) et les remet au thread de session ; il ne touche jamais le rover ;
  - `terrarover_remote::freenove` (implémenté) : couche anti-corruption qui traduit
    `CMD_MOTOR#…` en `Command` et `RoverEvent` en lignes `CMD_POWER#…`, sans que le cœur
    connaisse ce format. La traduction est pure (`freenove/protocol.rs` : `parse_message`,
    `encode_event`, `Session::handle_line` avec l'état d'une connexion) ; les serveurs
    `FreenoveRemoteServer` (`freenove/command_server.rs`, adaptateur **entrant** : produit des
    `Command`, et sortant : consomme des `RoverEvent`) et `VideoServer`
    (`freenove/video_server.rs`, adapte le port `Camera` au flux vidéo Freenove) ne font que les
    E/S. Les conversions d'unités (duty ±4095 → `Speed`, angle 0–180 → `Angle` centré, ordre
    mecanum → roues classiques par moyenne par côté) sont faites là et seulement là ([protocole-freenove.md](protocole-freenove.md)).
- **Pourquoi** : les interfaces natives (registres PCA9685, fronts GPIO, octets ADS7830, texte
  Freenove) n'ont rien à voir avec le vocabulaire du domaine (`WheelSpeeds`, `Distance`,
  `Command`). L'adaptateur concentre la conversion d'unités et le calibrage.
- **Alternatives écartées** : appeler directement les pilotes depuis le cœur (couplage
  matériel) ; un unique adaptateur « carte Freenove » implémentant tous les ports (impossible de
  remplacer un seul capteur, tests plus lourds).

```mermaid
classDiagram
    class Drivetrain {
        <<trait>>
        +set_wheels(speeds) Result
        +brake() Result
        +coast() Result
    }
    class PcaDrivetrain {
        -pca: Pca9685
        -map: MotorChannelMap
        -cache: per-channel Ticks
        -trip_flag: Arc~TripFlag~
        +set_wheels(speeds) Result
    }
    class Pca9685 {
        <<generic over embedded-hal I2c>>
        +init(i2c, address, frequency, delay) Result
        +attach(i2c, address, frequency) Pca9685
        +set_channels(first PwmChannel, ticks) Result
        +all_off() Result
    }
    class SimDrivetrain {
        -cache: per-wheel outputs
        -trip_flag: Arc~TripFlag~
        +calls() Vec~DrivetrainCall~
        +channel_writes() u64
    }
    Drivetrain <|.. PcaDrivetrain
    Drivetrain <|.. SimDrivetrain
    PcaDrivetrain --> Pca9685 : adapte
```

Côté réseau (`terrarover_remote::freenove`) :

```mermaid
classDiagram
    class Session {
        -head: HeadPose
        -reports: abonnements
        +handle_line(line) Result~Option~Command~~
        +encode_event(event) Option~String~
    }
    class LineBuffer {
        -pending: octets bornés
        +push(bytes, on_line)
    }
    class FreenoveRemoteServer {
        +bind(address, config) Result
        +spawn(commands, events) Result~ServerHandle~
    }
    class VideoServer {
        -camera: Arc~Camera~
        +bind(address, camera, config) Result
        +spawn() Result~ServerHandle~
    }
    class Camera {
        <<trait>>
        +latest_frame() Option~Frame~
    }
    FreenoveRemoteServer ..> LineBuffer : découpe le flux TCP
    FreenoveRemoteServer ..> Session : une par connexion
    Session ..> Command : produit
    Session ..> RoverEvent : encode
    VideoServer --> Camera : adapte
```

## 3. Strategy

- **Où** : `terrarover_core::modes` (`modes/mod.rs`) — trait `DriveMode`, implémentations
  `ManualMode` (`modes/manual.rs`), `ObstacleAvoidanceMode` (`modes/obstacle.rs`),
  `LineFollowingMode` (`modes/line.rs`), `LightFollowingMode` (`modes/light.rs`), toutes
  réexportées par `terrarover_core::modes` ; instanciation par la
  fabrique `modes::create` (§ 3 bis).
- **Pourquoi** : les quatre modes partagent la même forme (instantané capteurs → consigne) mais
  des algorithmes différents ; on change de mode à chaud sans `match` géant dans `Rover`. Les
  stratégies sont **pures** (pas d'E/S, temps fourni en entrée) : chacune se teste avec des
  valeurs littérales, sans même un adaptateur simulé. `required_sensors()` évite de lire un
  capteur coûteux (ultrason ≈ 20 ms) inutilement.
- **Alternatives écartées** :
  - `enum` de modes avec `match` dans `Rover::tick` : chaque nouveau mode modifie `Rover`,
    l'état interne des modes (phase de balayage, minuterie de ligne perdue) s'entasse dans `Rover` ;
  - génériques (`Rover<M: DriveMode>`) : le mode change à l'exécution, la répartition dynamique
    est nécessaire ; son coût (1 appel virtuel par cycle de 50 ms) est négligeable.

```mermaid
classDiagram
    class DriveMode {
        <<trait>>
        +kind() ModeKind
        +required_sensors() SensorSet
        +controls_head() bool
        +on_enter(now)
        +step(input) ModeOutput
    }
    class ManualMode
    class ObstacleAvoidanceMode {
        -sweep_index
        -position_since
        -measurements: left, center, right
    }
    class LineFollowingMode {
        -last_output
        -line_lost_since
    }
    class LightFollowingMode
    class Rover {
        -mode: Box~DriveMode~
    }
    DriveMode <|.. ManualMode
    DriveMode <|.. ObstacleAvoidanceMode
    DriveMode <|.. LineFollowingMode
    DriveMode <|.. LightFollowingMode
    Rover o-- DriveMode : mode actif
```

## 3 bis. Factory (fabrique simple)

- **Où** : `terrarover_core::modes::create(kind: ModeKind, config: &ModesConfig) -> Box<dyn DriveMode>`.
- **Pourquoi** : `Rover` reçoit un `ModeKind` (donnée d'une `Command::SetMode`) et doit obtenir
  une stratégie neuve, avec ses paramètres extraits de `ModesConfig` et ses minuteries remises à
  zéro. Centraliser ce `match` en un seul endroit évite que `Rover` connaisse les types concrets
  des modes et leurs paramètres ; ajouter un mode = une variante de `ModeKind` + une branche ici.
  Le `match` sur un enum `#[non_exhaustive]` interne au crate reste exhaustif : un mode oublié ne
  compile pas.
- **Alternatives écartées** :
  - Abstract Factory (trait `ModeFactory` injecté) : aucune variation de famille à injecter ; les
    tests construisent directement les modes concrets ;
  - registre dynamique de modes (`HashMap<ModeKind, Box<dyn Fn>>`) : indirection sans besoin
    d'extension à l'exécution ;
  - conserver une instance par mode et la réutiliser : état résiduel (phase de balayage, ligne
    perdue) d'une activation à l'autre.

```mermaid
flowchart LR
    CMD["Command::SetMode(kind)"] --> RV["Rover"]
    RV -->|"create(kind, config)"| F["modes::create"]
    F --> M1["ManualMode"]
    F --> M2["ObstacleAvoidanceMode"]
    F --> M3["LineFollowingMode"]
    F --> M4["LightFollowingMode"]
    F -->|"Box dyn DriveMode"| RV
```

## 4. State

- **Où** : `terrarover_core::state` — `enum RoverState { Booting, Idle, Active(ModeKind), Halted(HaltReason), ShuttingDown }`
  et fonction pure `RoverState::on(self, Trigger) -> Transition` (`Transition::To(état)`, `Stay`,
  `Rejected(CommandRejected)`) ; la façade `Rover` exécute les effets de bord. Testée sur toutes
  les paires état × déclencheur (11 × 17) contre une table de référence écrite à part.
- **Pourquoi** : la sûreté repose sur des règles d'état claires (« en `Halted`, aucun ordre de
  conduite n'est appliqué », « `Resume` seulement si la cause a disparu »). Une transition pure
  se teste exhaustivement (tous les couples état × déclencheur), et le compilateur signale tout
  état oublié dans un `match`.
- **Alternatives écartées** :
  - State « GoF » avec un objet par état (`Box<dyn RoverStateBehavior>`) : plus de code, transitions
    dispersées, pas d'exhaustivité vérifiée par le compilateur ;
  - **typestate** (`Rover<Idle>`, `Rover<Active>`) : les transitions sont déclenchées à
    l'exécution par le réseau et les capteurs, l'état n'est pas connu à la compilation ;
  - booléens épars (`is_halted`, `is_running`) : combinaisons incohérentes possibles.

```mermaid
stateDiagram-v2
    [*] --> Booting
    Booting --> Idle
    Idle --> Active : SetMode ou Drive
    Active --> Idle : Stop, LinkLost, timeouts
    Idle --> Halted : EmergencyStop, Fault, BatteryCritical, LoopStalled
    Active --> Halted : EmergencyStop, Fault, BatteryCritical, LoopStalled
    Halted --> Idle : Resume si cause disparue
    Halted --> Halted : WatchdogTripped (raison → LoopStalled)
    Idle --> ShuttingDown : Shutdown
    Active --> ShuttingDown : Shutdown
    Halted --> ShuttingDown : Shutdown
    ShuttingDown --> [*]
```

- **Seconde machine d'états** : `terrarover_remote::arbiter::RemoteArbiter` (ADR 0015 § 7),
  `FreenoveOpen` → `TrpActive` (tant qu'un `TrpLease` existe) → `Resuming { until }` →
  `FreenoveOpen`. Un `enum` privé
  derrière un `Mutex`, partagé par les serveurs Freenove et l'adaptateur TRP (`Arc` injecté par
  le runtime) ; `Resuming` redevient `FreenoveOpen` à la lecture une fois le délai écoulé
  (horloge `Clock` injectée, testée avec une horloge manuelle). `with_freenove` exécute la mise
  en file d'une commande Freenove sous le verrou : l'ordre « commande Freenove, puis `Stop` de
  la session TRP » est garanti. Ce n'est pas un Mediator (écarté) : l'arbitre ne relaie rien,
  il répond « Freenove peut-il piloter ? ».

```mermaid
stateDiagram-v2
    [*] --> FreenoveOpen
    FreenoveOpen --> TrpActive : enter_trp
    TrpActive --> Resuming : TrpLease détruit
    Resuming --> TrpActive : enter_trp
    Resuming --> FreenoveOpen : resume_delay écoulé
```

- **Machines d'états du navigateur** (`terrarover-pilot-web`, ADR 0015 étape 7) :
  - `connection::Connection` : la page garde **un** objet par WebSocket, alors que les états de
    `terrarover_trp::session` sont des typestates consommés (§ 12). Un `enum` privé `Phase`
    (`Handshake` → `AwaitingWelcome` → `Open` → `Closed`) les porte : chaque message reçu fait
    avancer la phase ; toute erreur laisse `Closed` (l'état est retiré par `mem::replace` et
    n'est remis qu'en cas de succès). Le typestate garde ses garanties à l'intérieur : la
    phase `Open` est la seule à détenir une `ClientSession`, donc la seule qui puisse envoyer.
  - `control::DriveStream` : flux de conduite (`Disarmed` → `Armed` → `Driving`), avec la règle
    « commandes au repos d'abord » : après l'ouverture, un `Stop`, un arrêt d'urgence ou un mode
    autonome, ainsi que lorsque le rover quitte lui-même la conduite manuelle (arrêt de sûreté,
    `Halted`), aucune conduite n'est envoyée avant un relâchement. Même règle quand un ordre
    tenu n'a pas été répété depuis plus que l'homme mort du rover (page figée : « conduite
    périmée », ADR 0015 note 50). Deux champs portent l'état (`armed`, `current`) ; les autres
    sont du temps et de la configuration. Les transitions sont testées sur `Millis` simulé.

```mermaid
stateDiagram-v2
    state "Connection (Phase)" as C {
        [*] --> Handshake : start (message 1)
        Handshake --> AwaitingWelcome : message 2 (Hello en file)
        AwaitingWelcome --> Open : Welcome
        AwaitingWelcome --> Closed : Goodbye ou erreur
        Open --> Closed : Goodbye, erreur, close, abort
        Handshake --> Closed : erreur (mauvaise clé)
    }
    state "DriveStream" as D {
        [*] --> Disarmed : session ouverte
        Disarmed --> Armed : conduite (0, 0)
        Armed --> Driving : conduite ≠ 0 (envoyée)
        Driving --> Driving : répétée toutes les 100 ms
        Driving --> Armed : conduite (0, 0) (envoyée une fois)
        Driving --> Disarmed : Stop, arrêt d'urgence, mode autonome, arrêt du rover, conduite périmée
        Armed --> Disarmed : Stop, arrêt d'urgence, mode autonome, arrêt du rover
    }
```

## 5. Command

- **Où** : `terrarover_core::command::Command` (enum), consommé par `Rover::handle_command`.
  Sur le canal de commandes, une `Command` voyage dans une `Request` (`terrarover_core::command`),
  qui peut porter un `RequestId` : le rover publie alors `RoverEvent::CommandOutcome` avec le
  résultat (`Rover::handle_request`, ADR 0016). Les commandes restent de simples données ;
  l'identifiant est à côté, pas dans chaque variante. Freenove, le superviseur et les signaux
  envoient des requêtes anonymes (`id: None`).
- **Pourquoi** : tous les adaptateurs entrants (TCP Freenove, signaux, superviseur du watchdog
  via `Command::WatchdogTripped`, tests, futur protocole maison) produisent le même type de donnée. Une `Command` traverse un canal entre threads, se
  journalise, se rejoue dans un test de scénario, et son traitement est centralisé (validation
  selon l'état, horodatage pour le timeout de commande).
- **Alternatives écartées** :
  - Command « GoF » avec objets exécutables (`Box<dyn Fn(&mut Rover)>`) : impossible à
    comparer, journaliser ou valider selon l'état, et donne aux adaptateurs un accès direct au
    cœur ;
  - méthodes directes (`rover.drive(...)`) appelées depuis le thread réseau : impose un verrou
    partagé sur `Rover`, contraire au modèle d'un seul propriétaire (ADR 0003).
- L'annulation (`undo`) du pattern classique n'a pas de sens ici et n'est pas implémentée.

```mermaid
sequenceDiagram
    participant R as adaptateur (ex. futur serveur TRP)
    participant Q as canal borné
    participant C as thread contrôle
    participant V as Rover
    participant O as ChannelObserver (filtre de l'adaptateur)
    R->>Q: try_send(Request { id, Command::SetMode(LineFollowing) })
    C->>Q: try_recv()
    Q-->>C: Request
    C->>V: handle_request(Request)
    V-->>C: Ok ou CommandRejected
    V->>O: RoverEvent::CommandOutcome { id, result } (si id présent)
    O-->>R: événement relayé (canal borné)
```

## 6. Observer

- **Où** : `terrarover_core::event` — trait `RoverObserver`, enum `RoverEvent`,
  `Rover::subscribe` ; observateurs `IndicatorObserver` (`terrarover_core::event::indicator`,
  réexporté par `terrarover_core::event`, **seul propriétaire** des ports `Buzzer`/`LedStrip`
  regroupés dans `IndicatorPorts`, ADR 0012), `EventRecorder` (`terrarover_sim::observer`,
  enregistreur pour les tests), `LogObserver` et `ChannelObserver` (`terrarover::observers`,
  implémentés : journal `tracing` et relais vers le thread réseau). Le binaire construit
  l'`IndicatorObserver` avec les `IndicatorPorts` de la composition et l'abonne
  (`terrarover::runtime::Runtime::start`).
- **Commandes d'indicateurs** : `Command::SetBuzzer`/`SetLeds` ne touchent aucun port dans
  `Rover` ; elles sont republiées en `RoverEvent::IndicatorRequested` et appliquées par
  `IndicatorObserver`, qui arbitre seul entre demandes opérateur et signaux d'état (alerte
  batterie, arrêt d'urgence).
- **Pourquoi** : plusieurs consommateurs indépendants (journal, télémétrie réseau, signalisation
  sonore/lumineuse, tests) veulent les mêmes événements ; `Rover` ne doit connaître aucun d'eux.
  Les tests s'abonnent avec un observateur enregistreur pour vérifier les transitions.
- **Contraintes** : appel synchrone depuis la boucle de contrôle → un observateur ne bloque
  jamais ; `ChannelObserver` relaie vers un `sync_channel` borné par `try_send` et compte les
  événements perdus. Il y en a **un par adaptateur réseau**, chacun avec son filtre
  (`EventFilter`) : `freenove_events` ne garde que `Telemetry` et `BatteryLow`, seuls utilisés
  par le protocole Freenove ; `trp_events` garde en plus `StateChanged`, `SafetyTripped` et
  `CommandOutcome` pour la session de commande TRP (ADR 0015 § 9).
- **Alternatives écartées** : bus d'événements global (Mediator / singleton, interdit par
  `CLAUDE.md` : pas de globales) ; canaux `crossbeam` de diffusion (dépendance supplémentaire
  pour un besoin couvert par un `Vec<Box<dyn RoverObserver>>`) ; scrutation de l'état par les
  autres threads (perte de transitions brèves).

```mermaid
classDiagram
    class RoverObserver {
        <<trait>>
        +on_event(event)
    }
    class Rover {
        -observers: Vec~Box~RoverObserver~~
        +subscribe(observer)
    }
    class LogObserver
    class ChannelObserver {
        -sender: SyncSender~RoverEvent~
        -filter: EventFilter
        -dropped: Arc~AtomicU64~
        +new(sender)
        +with_filter(sender, filter)
    }
    class IndicatorObserver {
        -buzzer: Option~Box~Buzzer~~
        -leds: Option~Box~LedStrip~~
        +on_event(event)
    }
    class Buzzer {
        <<trait>>
    }
    class LedStrip {
        <<trait>>
    }
    IndicatorObserver o-- Buzzer : seul propriétaire
    IndicatorObserver o-- LedStrip : seul propriétaire
    Rover o-- RoverObserver
    RoverObserver <|.. LogObserver
    RoverObserver <|.. ChannelObserver
    RoverObserver <|.. IndicatorObserver
    class EventRecorder {
        -events: shared list of RoverEvent
        +states() list of RoverState
    }
    RoverObserver <|.. EventRecorder
```

## 7. Facade

- **Où** : `terrarover_core::rover::Rover`.
- **Pourquoi** : le runtime n'a besoin que de `handle_request` (ou `handle_command`) et `tick` ; la façade masque
  l'orchestration (sûreté, lecture paresseuse des capteurs, stratégie, gouverneur, tête,
  événements) et garantit l'ordre des étapes du cycle. Elle est aussi le point unique où les
  ports sont possédés, donc où le `Drop` sécurisant s'applique.
- **Alternatives écartées** : exposer les sous-systèmes au runtime (le binaire réimplémenterait
  l'ordre du cycle, non testable sur PC) ; un objet `Rover` partagé par `Arc<Mutex<_>>`
  (contention, verrou tenu pendant des E/S lentes).
- **Seconde façade** : `terrarover::runtime::Runtime` (`crates/terrarover/src/runtime.rs`).
  `main` et les tests n'appellent que `Runtime::start(parts, &config)`,
  `run_until_signal(&mut signals)` et `shutdown()` ; la façade masque les threads `control`,
  `supervisor`, `remote-cmd`, `remote-video`, les canaux bornés, le `Heartbeat`, le `TripFlag`
  et l'ordre d'arrêt. Composer le matériel ou la simulation (`RuntimeParts`) reste à l'appelant,
  ce qui rend le runtime testable en entier sur PC (`tests/runtime_sim.rs`).

```mermaid
flowchart LR
    RT["runtime"] -->|"handle_request / tick"| F["Rover (Facade)"]
    F --> SM["RoverState"]
    F --> SF["safety"]
    F --> MD["DriveMode"]
    F --> HD["HeadController"]
    F --> KN["kinematics"]
    F --> EV["observers"]
    F --> PT["ports"]
```

```mermaid
flowchart LR
    MAIN["main / tests"] -->|"start · run_until_signal · shutdown"| RT["Runtime (Facade)"]
    RT --> CT["thread control<br/>(Rover)"]
    RT --> SV["thread supervisor<br/>(Supervisor)"]
    RT --> RC["remote-cmd<br/>(FreenoveRemoteServer)"]
    RT --> RV["remote-video<br/>(VideoServer)"]
    RT --> CG["CutOffGuard<br/>(cut_all au Drop)"]
```

- **Troisième façade** : `terrarover_pilot_web::bindings` (`ControlLink`, `VideoLink`,
  `isValidKey`). Le JavaScript de la page ne voit que des nombres, des chaînes et des
  `Uint8Array` : il appelle une méthode, vide `takeOutgoing()` dans la WebSocket et lit
  `takeUpdates()` (un tableau JSON aux noms stables, `"active:line-following"`). Clé, nonces,
  numéros de trame, heartbeat, répétition de la conduite, reconnexion et `takeover` restent en
  Rust, testés nativement (`ControlPilot`, `VideoPilot`, `ReconnectPolicy` derrière la classe
  `Reconnect`) ; la façade ne fait que convertir les types. Restent en JavaScript : les
  entrées (priorité tactile > manette > clavier), la suspension quand la page est masquée et la
  détection « pas de caméra » (ADR 0015, note 38).
- **Alternatives écartées** : exposer les types de fil au JavaScript (`serde-wasm-bindgen`) :
  la page dépendrait de l'encodage des `enum` de `terrarover-trp` ; écrire le heartbeat et la
  répétition en JavaScript : règles de sûreté écrites deux fois et non testées.

```mermaid
flowchart LR
    JS["app.js<br/>(WebSocket, clavier, manette, canvas)"] -->|"receive · poll · drive · stop…"| F["ControlLink / VideoLink / Reconnect (Facade)"]
    F --> CP["ControlPilot / VideoPilot"]
    CP --> CN["Connection (State)"]
    CN --> TS["terrarover_trp::session (Typestate)"]
    CP --> HB["Heartbeat"]
    F --> RP["ReconnectPolicy"]
    F -->|"takeOutgoing · takeUpdates (JSON)"| JS
```

## 8. Builder

- **Où** :
  - `terrarover_hardware::builder::HardwareBuilder` (implémenté, feature `linux`) :
    `HardwareBuilder::new(config, trip_flag).clock(clock).build()`. À partir de `HardwareConfig`,
    valide la configuration, ouvre le bus I²C une seule fois et le partage (`bus::SharedI2c`,
    § 11), initialise le PCA9685 (sorties coupées, 50 Hz) **avant** de créer les adaptateurs
    moteurs et servos, choisit les coefficients ADC selon la version du PCB, transmet le
    `TripFlag` aux adaptateurs PCA9685, réclame les lignes GPIO (refus explicite d'une ligne déjà
    utilisée, par exemple la console série sur GPIO14/15), ouvre le SPI des LED, ouvre un
    descripteur I²C séparé pour `PcaEmergencyStop`, puis rend un `HardwarePorts` (contenant
    `RoverPorts`, `IndicatorPorts` — buzzer et LED destinés à `IndicatorObserver` — et
    `Option<Arc<dyn Camera>>`, caméra non démarrée) ; en cas d'échec, les adaptateurs déjà créés
    sont détruits (moteurs à 0 par RAII) ;
  - `terrarover_sim::world::SimWorldBuilder` (implémenté) : décrit un scénario (pose initiale,
    murs, tracé de ligne, source lumineuse, tension batterie, paramètres physiques, `TripFlag`
    partagé) et produit un `SimWorld` dont tous les adaptateurs simulés sont reliés au même monde
    et à la même `ManualClock` ; `SimWorld::rover_ports()` et `indicator_ports()` rendent les
    ports à injecter, les pannes s'injectent ensuite par adaptateur (`faults()`).
- **Pourquoi** : la construction comporte un ordre imposé et des ressources partagées ; le
  builder rend cet ordre impossible à rater et garde `main` court. Côté tests, il rend les
  scénarios lisibles.
- **Alternatives écartées** :
  - Builder pour `Rover` : inutile, `RoverPorts` (tous champs obligatoires sauf `Option`) + `RoverConfig`
    (avec `Default`) suffisent, et le compilateur vérifie la complétude ;
  - Builder **typestate** (ports obligatoires vérifiés à la compilation) : génériques lourds
    pour un gain nul par rapport à une `struct` à champs publics ;
  - constructeurs ad hoc dans `main` : ordre d'initialisation dupliqué entre binaire et outils.

```mermaid
sequenceDiagram
    participant T as test
    participant B as SimWorldBuilder
    participant W as SimWorld
    participant R as Rover
    T->>B: builder, wall, line, trip_flag
    B-->>T: build() → SimWorld (adaptateurs + ManualClock)
    T->>W: rover_ports()
    W-->>T: RoverPorts (clones partageant l'état du monde)
    T->>R: Rover::new(ports, RoverConfig::default())
    loop scénario
        T->>R: handle_command / tick
        T->>W: advance(50 ms), pose(), board()
    end
```

Construction côté matériel (`terrarover_hardware::builder`) :

```mermaid
sequenceDiagram
    participant M as main
    participant B as HardwareBuilder
    participant I as I2cdev /dev/i2c-1
    participant P as Pca9685
    participant G as gpiocdev /dev/gpiochip0
    M->>B: HardwareBuilder::new(config, trip_flag).clock(clock)
    M->>B: build()
    B->>B: config.validate()
    B->>I: ouverture (partagée via SharedI2c)
    B->>P: Pca9685::init(bus, 0x40, 50 Hz) : ALL_LED_OFF, prescaler 121
    B->>B: PcaDrivetrain, PcaServo ×2 (TripFlag), AdcBattery, AdcLightSensor
    B->>G: lignes libres ? puis requêtes (IR, HC-SR04, buzzer)
    B->>B: SpiWs2812 (/dev/spidev0.0), RpicamCamera (non démarrée)
    B->>I: second descripteur pour PcaEmergencyStop
    B-->>M: HardwarePorts { rover, indicators, camera }
```

## 9. Newtype

- **Où** :
  - `terrarover_core::units` (implémenté) : `Speed`, `Angle`, `Distance`, `Voltage`,
    `Timestamp`, `Rgb` (`Rgb` est un type valeur à trois champs, rangé avec les newtypes) ;
  - `terrarover_hardware::chips` (implémenté) : `PwmChannel` (0–15), `Ticks` (0–4095, durée
    haute en 1/4096 de période), `PulseWidth` (µs), `AdcChannel` (0–7), `I2cAddress` (7 bits),
    `PwmFrequency` (24–1526 Hz, plage du prescaler) ; `terrarover_hardware::drivetrain::Duty`
    (±4095, rapport cyclique signé d'un moteur, seul point de conversion `Speed` → registre) ;
    `terrarover_hardware::config::GpioLine` (offset de ligne GPIO) ;
  - `terrarover_core::command::RequestId` (implémenté) : identifiant de corrélation d'une
    requête, non nul, créé **uniquement** par l'allocateur partagé `RequestIds` (champ privé) :
    deux adaptateurs ne peuvent pas obtenir le même (ADR 0016) ;
  - `terrarover_trp::wire` (implémenté) : `Permille` (puissance en millièmes, ±1000) et
    `HeadDegrees` (±90°), validés au décodage par `TryFrom` (serde `try_from`) : une valeur
    hors plage reçue du réseau est refusée, jamais saturée ; `VersionRange` (min ≤ max) ;
  - `terrarover_trp::crypto::Psk` (implémenté) : clé pré-partagée de 32 octets, dont le `Debug`
    n'affiche jamais le contenu, sans `PartialEq` (une comparaison naïve de secrets n'est pas en
    temps constant), effacée à sa destruction (§ 10) ;
  - `terrarover_pilot_web::time::Millis` (implémenté) : instant de l'horloge de la page
    (`performance.now()`) en millisecondes entières ; `from_js` sature (NaN, négatif, infini) au
    lieu de paniquer, `wrapping_u32` donne les 32 bits du `Ping` (aller-retour calculé en
    arithmétique modulaire).
- **Pourquoi** : les erreurs typiques d'un robot sont des confusions d'unités (cm/mm, degrés
  Freenove 0–180 contre angle centré, duty contre ratio). Le type porte l'invariant (bornes) et
  la conversion (`TryFrom`) est l'unique endroit où une valeur brute entre.
- **Alternatives écartées** : alias de type (`type Speed = f32`, aucune protection) ; crate
  `uom` (unités SI complètes, compilation plus lourde et inadapté au `Speed` normalisé).

```mermaid
flowchart LR
    RAW["f32 / u16 brut"] -->|"TryFrom, from_ratio_saturating"| NT["Speed, Angle, Distance..."]
    NT -->|"adaptateur"| HWV["Duty, PulseWidth"]
    HWV --> REG["registres PCA9685"]
```

## 10. RAII

- **Où** :
  - `SessionGuard` (`terrarover_remote::trp`, implémenté) : créé dès l'ouverture d'une session de
    commande TRP ; son `Drop` met `LinkLost` en file (tentatives bornées à ≈ 1 s pour ne jamais
    bloquer), quelle que soit la fin de la session : délai de lien, `Goodbye`, remplacement,
    arrêt, panique du thread ;
  - `Occupied` (`terrarover_remote::web`, implémenté) : créé par le serveur web au moment de la
    remise et porté par `NewSession` ; c'est un **compteur** de sessions vivantes du canal : le
    canal est « occupé » (sessions sans `takeover` refusées) tant qu'au moins une garde vit,
    pendant l'attente dans la file comme pendant un `takeover` où l'ancienne et la nouvelle
    session coexistent ; la destruction, même par panique, décrémente ;
  - `TrpLease` (`terrarover_remote::arbiter`, implémenté) : rendu par `RemoteArbiter::enter_trp` à
    la session de commande TRP ; son `Drop`, même lors d'une panique du thread de session, lance
    le délai de reprise : Freenove ne peut pas rester suspendu indéfiniment ;
  - `CameraUse` (`terrarover_remote::camera`, implémenté) : un utilisateur d'une `SharedCamera` ;
    son `Drop` décrémente le compteur et arrête la caméra s'il était le dernier, ce qui évite
    qu'un serveur vidéo Freenove fermé par l'arbitre arrête la caméra de la session vidéo TRP ;
  - `impl Drop for Psk` (`terrarover_trp::crypto`, implémenté) : libérer = **effacer le
    secret**. Les 32 octets de la clé pré-partagée sont remis à zéro par `zeroize` (écritures
    volatiles, que l'optimiseur ne peut pas supprimer comme écritures mortes) ; la copie
    décodée par `Psk::from_base64` est enveloppée dans `Zeroizing`. La copie gardée par `snow`
    pendant la poignée de main échappe à ce crate ;
  - `impl Drop for Rover` (`terrarover_core::rover`) : exécute `shutdown()` s'il n'a pas déjà eu
    lieu — `brake()` des moteurs (`cut_all()` si le frein échoue), tête centrée puis relâchée,
    transition vers `ShuttingDown` notifiée aux observateurs (best effort, erreurs journalisées) ;
  - `impl Drop for PcaDrivetrain` (`terrarover_hardware::drivetrain`, implémenté) : canaux moteurs
    à 0, en ignorant le cache et le `TripFlag` (écrire 0 ne peut jamais alimenter un moteur) —
    dernier filet même si `Rover` n'existe pas (outils, tests sur cible) ;
  - `impl Drop for RpicamCamera` (`terrarover_hardware::camera`, implémenté) : arrêt propre de
    `rpicam-vid` — SIGTERM (`rustix`, sans `unsafe`), attente bornée, puis `kill` + `wait`
    (capteur libéré proprement, pas de zombie) ;
  - `impl Drop for GpioBuzzer` et `impl Drop for SpiWs2812` (`terrarover_hardware::{buzzer,
    leds}`) : buzzer muet, LED éteintes, filet sous `IndicatorObserver` ;
  - `impl Drop for IndicatorObserver` (`terrarover_core::event::indicator`) : buzzer et LED éteints ;
  - descripteurs GPIO `gpiocdev` (`terrarover_hardware::gpio`) : lignes libérées à la destruction
    de la requête ;
  - `impl Drop for Runtime` et `CutOffGuard` (`terrarover::runtime`) : si `shutdown()` n'a pas
    été appelé (erreur, panique du thread principal), arrêt ordonné ; puis, **dans tous les
    cas**, `EmergencyStop::cut_all()` — y compris quand `Runtime::start` échoue après la
    composition (rover non initialisable) ;
  - `impl Drop for ServerHandle` (`terrarover_remote::freenove`) : lève le drapeau d'arrêt du
    serveur et joint son thread (borné par l'intervalle de scrutation et le délai d'écriture) ;
  - `impl Drop for ClockPump` (`terrarover::sim`) : arrête et joint le thread `sim-clock`.
- **Pourquoi** : la mise en sécurité est garantie sur tous les chemins de sortie qui déroulent
  la pile (retour normal, `?`, panique avec `panic = "unwind"`). Les chemins sans déroulement
  (SIGKILL, `abort`, plantage du noyau) sont couverts par d'autres couches (ADR 0007).
- **Contrainte** : un `Drop` ne panique jamais (erreurs ignorées et journalisées) ; une panique
  pendant un déroulement provoque un `abort` qui saute les `Drop` restants.
- **Alternatives écartées** : méthode `close()` explicite seule (oubliée sur les chemins
  d'erreur et de panique) ; gestionnaire `atexit`/panic hook global (globales, ordre incertain).

```mermaid
sequenceDiagram
    participant T as thread contrôle
    participant R as Rover
    participant D as PcaDrivetrain
    participant C as RpicamCamera
    T->>T: fin de boucle ou panique (unwind)
    T->>R: drop
    R->>D: brake()
    R->>D: drop → canaux moteurs à 0
    Note over C: détenue par le thread principal
    C->>C: drop → SIGTERM, attente bornée
    C->>C: si toujours vivant → kill + wait
```

```mermaid
sequenceDiagram
    participant M as main
    participant RT as Runtime
    participant CT as thread control
    participant S as ServerHandle (×2)
    participant G as CutOffGuard
    M->>RT: shutdown() (ou drop)
    RT->>CT: Command::Shutdown
    CT-->>RT: fin du thread (Rover détruit : frein puis canaux à 0)
    RT->>S: drop → drapeau d'arrêt, join
    RT->>G: drop
    G->>G: EmergencyStop::cut_all()
```

## 11. Proxy (bus I²C partagé)

- **Où** : `terrarover_hardware::bus::SharedI2c<BUS>` — `Arc<Mutex<BUS>>` qui implémente le
  trait `embedded_hal::i2c::I2c` en verrouillant le bus le temps d'une transaction.
- **Pourquoi** : le PCA9685 (moteurs, deux servos) et l'ADS7830 (batterie, lumière) partagent
  `/dev/i2c-1` ; chaque adaptateur reçoit son propre mandataire, clonable, `Send` et `'static`,
  donc utilisable dans un `Box<dyn Port>` déplacé vers le thread de contrôle. L'ADR 0004 prévoyait
  `embedded_hal_bus::i2c::ArcMutexDevice`, mais `embedded-hal-bus` 0.3.0 (dernière version) n'en
  propose pas pour l'I²C : seulement des périphériques empruntés (`MutexDevice<'a>`…) et un
  `RcDevice` non `Send`. `SharedI2c` en est l'équivalent possédé (≈ 30 lignes, même granularité
  de verrou que `MutexDevice`). Un verrou empoisonné est récupéré : un thread paniqué ne doit pas
  empêcher d'arrêter les moteurs.
- **Hors proxy** : `PcaEmergencyStop` n'utilise **pas** `SharedI2c` mais son propre descripteur
  (ADR 0007), pour rester opérant si le thread de contrôle est bloqué en tenant le verrou.
- **Alternatives écartées** : `MutexDevice<'static>` sur un `Mutex` volontairement fuité
  (`Box::leak`, refusé par l'ADR 0004) ; un `Arc<Mutex<I2cdev>>` manipulé directement par chaque
  adaptateur (pilotes non génériques, non testables avec `embedded-hal-mock`) ; un thread
  propriétaire du bus avec canal de requêtes (latence et complexité sans besoin).

```mermaid
classDiagram
    class I2c {
        <<trait embedded-hal>>
        +write(address, bytes) Result
        +read(address, buffer) Result
    }
    class SharedI2c {
        -bus: Arc~Mutex~I2cdev~~
        +clone() SharedI2c
    }
    class I2cdev {
        <<linux-embedded-hal>>
    }
    class Pca9685
    class Ads7830
    I2c <|.. SharedI2c
    I2c <|.. I2cdev
    SharedI2c --> I2cdev : verrouille le temps d'une transaction
    Pca9685 --> I2c : moteurs, servos
    Ads7830 --> I2c : batterie, lumière
```

## 12. Typestate (session TRP)

- **Où** : `terrarover_trp::session` (crate `terrarover-trp`, ADR 0015 § 3 et § 4). Côté
  rover : `ServerHandshake` → `ServerAwaitingHello` → `Authenticated` → `ServerSession` ;
  côté navigateur : `ClientHandshake` → `ClientAwaitingWelcome` → `ClientSession`. Chaque
  étape consomme la précédente (`self` par valeur). `Session<S: Side>` est générique sur un
  marqueur scellé (`Client`, `Server`) qui fixe les types de messages envoyés et reçus.
- **Pourquoi** : l'ordre de la session est une règle de sécurité. Le compilateur interdit
  d'envoyer un ordre avant la poignée de main, de traiter un ordre avant le `Hello` (seul
  message qui prouve la détention de la clé, le premier message Noise pouvant être rejoué),
  ou de relire un `Hello`. Contrairement au `Rover`, dont l'état change à l'exécution, une
  session progresse une seule fois et dans un seul sens : chaque étape est connue du code
  appelant.
- **Alternatives écartées** : un `enum` d'états avec `match` à chaque message (les erreurs
  d'ordre deviennent des erreurs d'exécution) ; laisser `snow` porter seul l'état (il ne
  connaît ni le `Hello`, ni les versions, ni la numérotation).
- **Dans le navigateur** : la page garde un objet par WebSocket ; `terrarover_pilot_web::
  connection::Connection` range donc les typestates du client dans un `enum` (pattern State,
  § 4). Les garanties restent : seule la phase `Open` détient une `ClientSession`.

```mermaid
stateDiagram-v2
    state "Rover" as R {
        [*] --> ServerHandshake
        ServerHandshake --> ServerAwaitingHello : respond(message 1)
        ServerAwaitingHello --> Authenticated : receive_hello, version commune
        ServerAwaitingHello --> [*] : aucune version commune (Goodbye)
        Authenticated --> ServerSession : welcome
        Authenticated --> [*] : refuse (Busy)
    }
    state "Navigateur" as C {
        [*] --> ClientHandshake : start (message 1)
        ClientHandshake --> ClientAwaitingWelcome : finish(message 2), envoie Hello
        ClientAwaitingWelcome --> ClientSession : receive(Welcome)
        ClientAwaitingWelcome --> [*] : Goodbye ou version non proposée
    }
```

---

## Patterns envisagés et écartés

| Pattern | Contexte envisagé | Raison du rejet |
|---|---|---|
| Typestate | Init du PCA9685 (`Pca9685<Unconfigured>` → `<Ready>`) ; `Rover<State>` | Le constructeur `Pca9685::init` configure la fréquence, l'état non configuré n'est donc pas représentable ; l'état du rover change à l'exécution. (Retenu en revanche pour la session TRP, § 12.) |
| Null Object | Buzzer et LED absents | `Option<Box<dyn Buzzer>>` est explicite et idiomatique. |
| Decorator | Empiler gouverneur de vitesse et rampe autour de `Drivetrain` | La sûreté doit voir l'état et le mode ; une fonction `SpeedGovernor::limit` appelée par la façade est plus simple à lire et à tester. |
| Singleton / registre global | Accès au bus I²C | Interdit (`CLAUDE.md`) ; le bus est partagé par `bus::SharedI2c` (§ 11) et injecté. |
| Mediator / bus d'événements | Communication entre threads | Deux canaux bornés suffisent (`Command` entrant, `RoverEvent` sortant). |
