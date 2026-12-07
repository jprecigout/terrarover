# Design patterns de TerraRover

Chaque pattern de ce document est **nommé dans le doc-comment** du type concerné
(ex. `/// Strategy pattern: ...`). Ajouter un pattern au code sans mettre à jour ce fichier rend
le travail incomplet (`CLAUDE.md`). Un pattern n'est retenu que s'il simplifie le code.

**État d'implémentation** : les patterns de `terrarover-core` et `terrarover-sim` sont en place
dans le code aux chemins indiqués ci-dessous ; ceux de `terrarover-hardware`,
`terrarover-remote` et du binaire sont encore à l'état de conception (crates non créés).

| Pattern | Module | En une phrase |
|---|---|---|
| [Ports & Adapters](#1-ports--adapters-architecture-hexagonale) | tout le workspace | Le cœur ne voit que des traits. |
| [Adapter](#2-adapter) | `terrarover_sim::{actuators, sensors, camera}` ; prévu : `terrarover_hardware::*`, `terrarover_remote::freenove` | Traduire un matériel ou un protocole vers un port. |
| [Strategy](#3-strategy) | `terrarover_core::modes::{manual, obstacle, line, light}` | Un mode de conduite = un objet interchangeable. |
| [Factory](#3-bis-factory-fabrique-simple) | `terrarover_core::modes::create` | Un `ModeKind` → la stratégie configurée. |
| [State](#4-state) | `terrarover_core::state` | Cycle de vie du rover par `enum` et transition pure. |
| [Command](#5-command) | `terrarover_core::command` | Les ordres sont des données. |
| [Observer](#6-observer) | `terrarover_core::event` (+ `event::indicator`), `terrarover_sim::observer` | Diffuser les événements sans couplage. |
| [Facade](#7-facade) | `terrarover_core::rover` | `Rover` : deux méthodes pour tout piloter. |
| [Builder](#8-builder) | `terrarover_sim::world::SimWorldBuilder` ; prévu : `terrarover_hardware::builder` | Construire un ensemble cohérent d'adaptateurs. |
| [Newtype](#9-newtype) | `terrarover_core::units` ; prévu : `terrarover_hardware::chips` | Unités et grandeurs matérielles typées. |
| [RAII](#10-raii) | `terrarover_core::rover`, `terrarover_core::event::indicator` ; prévu : `terrarover_hardware::{drivetrain, camera}` | Libérer = mettre en sécurité. |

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
    `camera::RpicamCamera`, `emergency::PcaEmergencyStop` ;
  - `terrarover_sim::actuators::{SimDrivetrain, SimServo, SimEmergencyStop, SimBuzzer, SimLedStrip}`,
    `terrarover_sim::sensors::{SimDistanceSensor, SimLineSensor, SimLightSensor, SimBatteryMonitor}`,
    `terrarover_sim::camera::SimCamera`, `terrarover_sim::clock::ManualClock` (port `Clock`
    sur un compteur avancé à la main par les tests) (implémentés) ; `SimDrivetrain` reproduit le cache de
    canaux de `PcaDrivetrain` et le refus d'écriture sous `TripFlag`, ce qui permet de tester la
    chaîne d'arrêt sur PC ;
  - `terrarover_remote::freenove` : couche anti-corruption qui traduit `CMD_MOTOR#…` en `Command`
    et `RoverEvent` en lignes `CMD_POWER#…`, sans que le cœur connaisse ce format.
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
        -last: per-channel cache
        +set_wheels(speeds) Result
    }
    class Pca9685 {
        <<generic over embedded-hal I2c>>
        +set_duty(PwmChannel, Duty) Result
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

## 5. Command

- **Où** : `terrarover_core::command::Command` (enum), consommé par `Rover::handle_command`.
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
    participant R as FreenoveRemoteServer
    participant Q as canal borné
    participant C as thread contrôle
    participant V as Rover
    R->>Q: try_send(Command::SetMode(LineFollowing))
    C->>Q: try_recv()
    Q-->>C: Command
    C->>V: handle_command(Command)
    V-->>C: Ok ou CommandRejected
```

## 6. Observer

- **Où** : `terrarover_core::event` — trait `RoverObserver`, enum `RoverEvent`,
  `Rover::subscribe` ; observateurs `IndicatorObserver` (`terrarover_core::event::indicator`,
  réexporté par `terrarover_core::event`, **seul propriétaire** des ports `Buzzer`/`LedStrip`
  regroupés dans `IndicatorPorts`, ADR 0012), `EventRecorder` (`terrarover_sim::observer`,
  enregistreur pour les tests) ; prévus : `LogObserver` et `ChannelObserver` (binaire).
- **Commandes d'indicateurs** : `Command::SetBuzzer`/`SetLeds` ne touchent aucun port dans
  `Rover` ; elles sont republiées en `RoverEvent::IndicatorRequested` et appliquées par
  `IndicatorObserver`, qui arbitre seul entre demandes opérateur et signaux d'état (alerte
  batterie, arrêt d'urgence).
- **Pourquoi** : plusieurs consommateurs indépendants (journal, télémétrie réseau, signalisation
  sonore/lumineuse, tests) veulent les mêmes événements ; `Rover` ne doit connaître aucun d'eux.
  Les tests s'abonnent avec un observateur enregistreur pour vérifier les transitions.
- **Contraintes** : appel synchrone depuis la boucle de contrôle → un observateur ne bloque
  jamais ; `ChannelObserver` relaie vers un `sync_channel` borné par `try_send` et compte les
  événements perdus.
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
        -tx: SyncSender~RoverEvent~
        -dropped: u64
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
- **Pourquoi** : le runtime n'a besoin que de `handle_command` et `tick` ; la façade masque
  l'orchestration (sûreté, lecture paresseuse des capteurs, stratégie, gouverneur, tête,
  événements) et garantit l'ordre des étapes du cycle. Elle est aussi le point unique où les
  ports sont possédés, donc où le `Drop` sécurisant s'applique.
- **Alternatives écartées** : exposer les sous-systèmes au runtime (le binaire réimplémenterait
  l'ordre du cycle, non testable sur PC) ; un objet `Rover` partagé par `Arc<Mutex<_>>`
  (contention, verrou tenu pendant des E/S lentes).

```mermaid
flowchart LR
    RT["runtime"] -->|"handle_command / tick"| F["Rover (Facade)"]
    F --> SM["RoverState"]
    F --> SF["safety"]
    F --> MD["DriveMode"]
    F --> HD["HeadController"]
    F --> KN["kinematics"]
    F --> EV["observers"]
    F --> PT["ports"]
```

## 8. Builder

- **Où** :
  - `terrarover_hardware::builder::HardwareBuilder` : à partir de `HardwareConfig`, ouvre le bus
    I²C une seule fois et le partage (`embedded-hal-bus`), initialise le PCA9685 à 50 Hz **avant**
    de créer les adaptateurs moteurs et servos, choisit les coefficients ADC selon la version du
    PCB, transmet le `TripFlag` aux adaptateurs PCA9685, ouvre un descripteur I²C séparé pour
    `PcaEmergencyStop`, puis rend un `HardwarePorts` (contenant `RoverPorts`, `IndicatorPorts`
    — buzzer et LED destinés à `IndicatorObserver` — et `Arc<dyn Camera>`) ;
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

Construction prévue côté matériel :

```mermaid
sequenceDiagram
    participant M as main
    participant B as HardwareBuilder
    participant I as I2cdev /dev/i2c-1
    participant P as Pca9685
    M->>B: HardwareBuilder::new(&config, trip_flag)
    B->>I: ouverture (partagée via ArcMutexDevice)
    B->>P: Pca9685::init(bus, 0x40, 50 Hz)
    B->>B: PcaDrivetrain, PcaServo ×2, AdcBattery, AdcLightSensor
    B->>B: HcSr04, IrLineSensor, GpioBuzzer, SpiWs2812, RpicamCamera
    B->>I: second descripteur pour PcaEmergencyStop
    B-->>M: HardwarePorts
```

## 9. Newtype

- **Où** :
  - `terrarover_core::units` (implémenté) : `Speed`, `Angle`, `Distance`, `Voltage`,
    `Timestamp`, `Rgb` (`Rgb` est un type valeur à trois champs, rangé avec les newtypes) ;
  - `terrarover_hardware::chips` : `Duty` (±4095), `PwmChannel` (0–15), `PulseWidth` (µs),
    `AdcChannel` (0–7).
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
  - `impl Drop for Rover` (`terrarover_core::rover`) : exécute `shutdown()` s'il n'a pas déjà eu
    lieu — `brake()` des moteurs (`cut_all()` si le frein échoue), tête centrée puis relâchée,
    transition vers `ShuttingDown` notifiée aux observateurs (best effort, erreurs journalisées) ;
  - `impl Drop for PcaDrivetrain` : canaux moteurs à 0 — dernier filet même si `Rover` n'existe pas
    (outils, tests sur cible) ;
  - `impl Drop for RpicamCamera` : arrêt propre de `rpicam-vid` — SIGTERM (`rustix`, sans `unsafe`),
    attente bornée, puis `kill` + `wait` (capteur libéré proprement, pas de zombie) ;
  - `impl Drop for IndicatorObserver` (`terrarover_core::event::indicator`) : buzzer et LED éteints ;
  - descripteurs GPIO `gpiocdev` : lignes libérées à la destruction de la requête.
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

---

## Patterns envisagés et écartés

| Pattern | Contexte envisagé | Raison du rejet |
|---|---|---|
| Typestate | Init du PCA9685 (`Pca9685<Unconfigured>` → `<Ready>`) ; `Rover<State>` | Le constructeur `Pca9685::init` configure la fréquence, l'état non configuré n'est donc pas représentable ; l'état du rover change à l'exécution. |
| Null Object | Buzzer et LED absents | `Option<Box<dyn Buzzer>>` est explicite et idiomatique. |
| Decorator | Empiler gouverneur de vitesse et rampe autour de `Drivetrain` | La sûreté doit voir l'état et le mode ; une fonction `SpeedGovernor::limit` appelée par la façade est plus simple à lire et à tester. |
| Singleton / registre global | Accès au bus I²C | Interdit (`CLAUDE.md`) ; le bus est partagé par `embedded-hal-bus` et injecté. |
| Mediator / bus d'événements | Communication entre threads | Deux canaux bornés suffisent (`Command` entrant, `RoverEvent` sortant). |
