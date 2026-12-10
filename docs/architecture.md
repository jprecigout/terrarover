# Architecture de TerraRover

Ce document décrit l'architecture logicielle de TerraRover : découpage en crates, ports
(traits) et adaptateurs, flux de données, machine d'états, chaîne d'arrêt sûr et contraintes de
la cible. Les décisions qui le fondent sont tracées dans les [ADR](adr/) ; les patterns sont
détaillés dans [design-patterns.md](design-patterns.md) ; le matériel dans [materiel.md](materiel.md).

## 1. Objectifs et contraintes

| Objectif | Traduction architecturale |
|---|---|
| Cœur testable sur PC | Le cœur (`terrarover-core`) ne dépend d'aucun crate matériel ; tout passe par des ports (ADR 0001). |
| Indépendance vis-à-vis de la carte | Pi 3 et Zero 2 W diffèrent par la configuration uniquement (chemins `/dev`, budget caméra). |
| Arrêt sûr | Défense en profondeur : timeout de commande, watchdog de boucle, coupure I²C indépendante, `Drop`, `systemd` (ADR 0007). |
| Cible contrainte (Zero 2 W : 512 Mo, 4 × A53) | Threads synchrones peu nombreux, pas de runtime async (ADR 0003), caméra dans un processus séparé (ADR 0005), dépendances légères. |
| Évolutivité | Nouveaux modes de conduite = nouvelle `Strategy` ; nouveau matériel = nouvel adaptateur ; nouveau protocole = nouvel adaptateur entrant. |

## 2. Vue d'ensemble hexagonale

Le cœur est entouré de **ports entrants** (ce que le monde demande au rover : `Command`) et de
**ports sortants** (ce dont le rover a besoin : moteurs, capteurs, horloge, observateurs).
Les adaptateurs implémentent les ports sortants ou produisent des `Command`.

```mermaid
flowchart LR
    subgraph IN["Adaptateurs entrants (pilotants)"]
        REMOTE["FreenoveRemoteServer<br/>(terrarover-remote)"]
        SIGNALS["SignalHandler<br/>(terrarover, binaire)"]
        SUPERV["Supervisor<br/>(terrarover, binaire)"]
        TESTS["Scénarios de test<br/>(tests/)"]
    end

    subgraph CORE["terrarover-core (aucune E/S)"]
        CMD["Request<br/>(Command + RequestId?)"]
        ROVER["Rover (Facade)"]
        SM["RoverState<br/>(machine d'états)"]
        MODES["DriveMode<br/>(Strategy)"]
        SAFETY["safety :<br/>Deadline · SpeedGovernor · LoopWatchdog"]
        KIN["kinematics :<br/>mix_arcade"]
        EVT["RoverEvent → RoverObserver"]
        PORTS["Ports sortants (traits)"]
    end

    subgraph OUT["Adaptateurs sortants (pilotés)"]
        HW["terrarover-hardware<br/>PCA9685 · ADS7830 · HC-SR04 · IR · buzzer · WS2812 · rpicam-vid"]
        SIM["terrarover-sim<br/>adaptateurs simulés · SimWorld"]
        OBS["Observateurs :<br/>LogObserver · ChannelObserver ·<br/>IndicatorObserver (possède Buzzer, LedStrip)"]
    end

    REMOTE -->|"Request anonyme"| CMD
    SIGNALS -->|"Command::Shutdown"| CMD
    SUPERV -->|"Command::WatchdogTripped"| CMD
    TESTS -->|Request| CMD
    CMD --> ROVER
    ROVER --> SM
    ROVER --> MODES
    ROVER --> SAFETY
    MODES --> KIN
    ROVER --> EVT
    ROVER --> PORTS
    HW -.->|implémente| PORTS
    SIM -.->|implémente| PORTS
    OBS -.->|implémente| EVT
```

Règle de dépendance : **toutes les flèches de compilation pointent vers `terrarover-core`**. Le
cœur ne connaît ni `linux-embedded-hal`, ni `gpiocdev`, ni `rustix`, ni TCP, ni `rpicam-vid`.

## 3. Découpage en crates

```mermaid
flowchart BT
    CORE["terrarover-core<br/>lib · domaine + application"]
    HW["terrarover-hardware<br/>lib · adaptateurs Linux"]
    SIM["terrarover-sim<br/>lib · adaptateurs simulés"]
    REM["terrarover-remote<br/>lib · protocole réseau"]
    TRP["terrarover-trp<br/>lib · protocole TRP sans E/S<br/>(aussi compilé en WebAssembly)"]
    BIN["terrarover<br/>bin · racine de composition"]
    PW["terrarover-pilot-web<br/>cdylib WebAssembly · client navigateur"]

    HW --> CORE
    SIM --> CORE
    REM --> CORE
    BIN --> CORE
    BIN --> HW
    BIN --> REM
    BIN -.->|"feature sim"| SIM
    REM --> TRP
    PW --> TRP
    BIN -.->|"page intégrée à la compilation<br/>(build.rs, pas de dépendance Cargo de production)"| PW
    BIN -.->|"dev-dependency, tests/pilot_client.rs"| PW
    CORE -.->|"dev-dependency, tests/ uniquement"| SIM
```

| Crate | Type | Responsabilité unique | Dépendances externes |
|---|---|---|---|
| `terrarover-core` | lib | Règles métier : unités, ports, commandes, machine d'états, modes de conduite, sûreté logique, événements. Aucune E/S. | `thiserror`, `tracing` (façade seule) ; `serde` derrière la feature `serde` |
| `terrarover-hardware` | lib | Adaptateurs Linux des ports : pilotes de puces génériques sur `embedded-hal` (PCA9685, ADS7830), GPIO (HC-SR04, IR, buzzer), SPI (WS2812), caméra (`rpicam-vid`), arrêt d'urgence, `HardwareBuilder`. | `embedded-hal` 1.0, `linux-embedded-hal` 0.5 (I²C, SPI), `gpiocdev` 0.8, `rustix` 1.1 (signaux au processus caméra, sans `unsafe`), `thiserror`, `tracing` ; `serde` derrière la feature du même nom ; dev : `embedded-hal-mock` 0.11. Pas d'`embedded-hal-bus` : voir § 3.1 |
| `terrarover-sim` | lib | Équivalents simulés de chaque port, horloge manuelle, monde 2D (`SimWorld`) avec obstacles et ligne, injection de pannes. | `thiserror` |
| `terrarover-remote` | lib | Adaptateur entrant/sortant réseau : protocole TCP du client Freenove (commandes port 5000, vidéo port 8000), traduction ↔ `Command`/`RoverEvent` ; arbitre Freenove/TRP et caméra partagée ; serveur HTTPS/WebSocket du client navigateur (`web`, ADR 0015). | `terrarover-trp`, `thiserror`, `tracing`, `rustls` 0.23 (fournisseur `ring`), `rustls-pki-types` 1, `tungstenite` 0.30 (sans TLS intégré), `httparse` 1 ; dev : `terrarover-sim`, `rcgen` 0.14 |
| `terrarover-trp` | lib | Protocole TRP (ADR 0015) sans E/S, partagé par le rover et le client navigateur : types de fil validés, encodage `postcard`, clé pré-partagée, session Noise `NNpsk0` en typestate, découpage vidéo. Ne dépend **pas** du cœur : les conversions ↔ `Command`/`RoverEvent` sont dans l'adaptateur (`terrarover-remote::trp`, étape 5). | `snow` 0.10 (sans fonctionnalités par défaut), `postcard` 1, `serde`, `base64` 0.22, `zeroize` 1, `thiserror` |
| `terrarover-pilot-web` | cdylib + lib | Client navigateur (ADR 0015 étape 7) : sessions de commande et de vidéo, heartbeat, répétition de la conduite, chien de garde du lien, étiquetage des acquittements, réassemblage des images ; politique de reconnexion (`ReconnectPolicy`) ; façade `wasm-bindgen` (`ControlLink`, `VideoLink`, `Reconnect`) utilisée par la page `www/` (HTML, CSS, JavaScript). Compilé en `wasm32-unknown-unknown` par `scripts/build-pilot-web.sh` ; la logique est testée nativement. | `terrarover-trp`, `wasm-bindgen` 0.2, `serde`, `serde_json` 1, `thiserror` ; `getrandom` 0.4 (backend `wasm_js`) pour la cible WebAssembly seulement |
| `terrarover` | bin (+ lib pour les tests) | Racine de composition : configuration TOML, construction des adaptateurs, threads, signaux, journalisation, sous-commandes `run` / `stop`. | `anyhow`, `serde`, `toml` 1, `tracing-subscriber` 0.3, `signal-hook` 0.4, `lexopt` 0.3 ; `linux-embedded-hal` (sous-commande `stop`, cibles Linux) ; `terrarover-sim` derrière la feature `sim` (**non** activée par défaut, ADR 0002 règle 5 : `--features sim`) ; dev : `terrarover-pilot-web`, `rcgen`, `rustls`, `rustls-pki-types`, `tungstenite` |

Justification détaillée et alternatives : ADR 0002. Points saillants :

- `terrarover-core` regroupe domaine **et** services applicatifs (`Rover`) : les séparer en deux
  crates n'apporterait aucune frontière utile à cette taille de projet.
- Les tests d'intégration du cœur (`crates/terrarover-core/tests/`) utilisent `terrarover-sim` en
  `dev-dependency`. Les tests unitaires internes (`#[cfg(test)]`) n'utilisent **pas**
  `terrarover-sim` (le cycle de dev-dependency produirait deux versions incompatibles du cœur) :
  ils utilisent de petits faux locaux.
- `terrarover-hardware` compile sur PC (x86_64 Linux) : les pilotes de puces et la logique des
  adaptateurs sont testés avec `embedded-hal-mock` (ou un faux local) sans Raspberry Pi. Tout ce
  qui touche Linux (`linux-embedded-hal`, `gpiocdev`, `rustix`, processus `rpicam-vid`, modules
  `gpio` et `builder`) est derrière la feature `linux`, active par défaut ; sans elle
  (`--no-default-features`), le crate compile sur toute plateforme et ses tests unitaires
  passent ; avec elle sur une cible non Linux, `compile_error!` l'explique.
- `#![forbid(unsafe_code)]` dans tous les crates ; aucune des dépendances retenues n'impose de
  `unsafe` dans notre code.

Arborescence cible :

```text
terrarover/
├── Cargo.toml              # workspace (resolver 3, edition 2024), [workspace.dependencies]
├── rustfmt.toml
├── Cross.toml              # compilation croisée (ADR 0006)
├── config/
│   ├── terrarover.example.toml
│   └── sim.toml
├── deploy/                 # copié dans l'archive de déploiement (docs/deploiement.md)
│   ├── terrarover.service  # unité systemd (ExecStartPre/ExecStopPost = terrarover stop)
│   ├── install.sh          # sur le Pi : installation et mise à jour idempotentes
│   └── uninstall.sh        # sur le Pi : désinstallation (--purge)
├── scripts/                # sur le PC
│   ├── build-pilot-web.sh  # page de pilotage WASM → crates/terrarover-pilot-web/pkg/
│   ├── package.sh          # page, cross build + dist/terrarover-<version>-aarch64.tar.gz + SHA-256
│   ├── deploy.sh           # package, scp, sudo ./install.sh par ssh
│   └── test-install.sh     # tests des scripts sans Pi (fausses commandes système)
├── crates/
│   ├── terrarover-core/
│   │   ├── src/{lib.rs, units.rs, command.rs, state.rs, kinematics.rs, safety.rs,
│   │   │        head.rs, config.rs, rover.rs,
│   │   │        ports/{mod.rs, actuators.rs, sensors.rs, camera.rs, clock.rs},
│   │   │        event/{mod.rs, indicator.rs},
│   │   │        modes/{mod.rs, manual.rs, obstacle.rs, line.rs, light.rs}}
│   │   └── tests/          # scénarios avec terrarover-sim
│   ├── terrarover-hardware/
│   │   ├── src/{lib.rs, error.rs, bus.rs, chips/{mod.rs, pca9685.rs, ads7830.rs},
│   │   │        drivetrain.rs, servo.rs, analog.rs, ultrasonic.rs, line.rs, buzzer.rs,
│   │   │        leds.rs, camera.rs, emergency.rs, config.rs, gpio.rs, builder.rs}
│   │   └── tests/safety_chain.rs
│   ├── terrarover-sim/
│   │   └── src/{lib.rs, clock.rs, actuators.rs, sensors.rs, world.rs, fault.rs, camera.rs,
│   │            observer.rs}
│   ├── terrarover-trp/                                 # protocole TRP sans E/S (aussi WASM)
│   │   └── src/{lib.rs, error.rs, wire.rs, codec.rs, crypto.rs, session.rs, video.rs}
│   ├── terrarover-pilot-web/                           # client navigateur (WASM, ADR 0015 ét. 7)
│   │   ├── src/{lib.rs, bindings.rs, connection.rs, control.rs, error.rs, heartbeat.rs,
│   │   │        reconnect.rs, time.rs, update.rs, video.rs}
│   │   ├── www/{index.html, style.css, app.js}            # page, servie telle quelle
│   │   └── pkg/                                          # produit par build-pilot-web.sh (ignoré par git)
│   ├── terrarover-remote/
│   │   ├── src/{lib.rs, arbiter.rs, camera.rs, net.rs,
│   │   │        freenove/{mod.rs, protocol.rs, command_server.rs, keepalive.rs, video_server.rs},
│   │   │        web/{mod.rs, http.rs, site.rs, backoff.rs},
│   │   │        trp/{mod.rs, control.rs, convert.rs, video.rs}}
│   │   └── tests/{command_server.rs, video_server.rs,     # TCP sur 127.0.0.1, port 0
│   │              web_server.rs, trp_sessions.rs}        # TLS réel, certificat généré (rcgen)
│   └── terrarover/
│       ├── build.rs                                      # commit Git court (bannière), page de pilotage
│       ├── src/{main.rs, lib.rs, banner.rs, config.rs, runtime.rs, observers.rs, pilot_site.rs,
│       │        secrets.rs, sim.rs}
│       └── tests/                                        # runtime simulé, exécutable, client navigateur natif (ADR 0015 ét. 8)
│           ├── {runtime_sim.rs, runtime_trp.rs, pilot_client.rs, cli.rs}
│           └── common/{mod.rs, native.rs}
├── README.md               # lancer en simulation et sur le Pi
└── docs/
```

**État d'avancement** : les sept crates de l'arborescence sont membres du workspace
(`terrarover-core`, `terrarover-hardware`, `terrarover-remote`, `terrarover-sim`,
`terrarover-trp`, `terrarover-pilot-web`, `terrarover`) ;
`config/terrarover.example.toml`, `config/sim.toml`, `deploy/` (unité systemd, scripts
d'installation), `scripts/` (page de pilotage, archive, déploiement, tests des scripts) et
`Cross.toml` (ADR 0006 ; transmet `TERRAROVER_REQUIRE_PILOT_WEB` au conteneur) existent.
`config/zero2w.toml` reste à écrire. Le profil `release` (ADR 0006,
dont `panic = "unwind"`) est en place. Écarts d'implémentation : § 3.1 (matériel), § 3.2
(réseau), § 3.3 (binaire).

### 3.1 Écarts d'implémentation de `terrarover-hardware` (validés)

Écarts entre la conception initiale (ADR 0004, 0005, § 4, § 12) et le code, validés par les
revues `rust-senior-developer` et `software-architect` du 2026-12-07 (l'ADR 0004 a été réécrit en
conséquence) :

| # | Conception | Implémentation | Raison |
|---|---|---|---|
| 1 | Bus partagé par `embedded_hal_bus::i2c::ArcMutexDevice` (ADR 0004) | `terrarover_hardware::bus::SharedI2c` (`Arc<Mutex<_>>` implémentant `I2c`, pattern Proxy) ; `embedded-hal-bus` n'est plus une dépendance | `embedded-hal-bus` 0.3.0, dernière version, n'a pas d'`ArcMutexDevice` pour l'I²C (seulement des périphériques empruntés et un `RcDevice` non `Send`) |
| 2 | `pwm-pca9685` évalué en premier | Pilote maison `chips::pca9685` | Le crate gère embedded-hal 1.x, mais il faut maîtriser les octets (écriture contiguë des seuls canaux moteurs modifiés, second handle sans reconfiguration pour l'arrêt d'urgence) et les tester octet par octet |
| 3 | Init Freenove : `MODE1 = 0x00`, prescaler | `Pca9685::init` : `ALL_LED_OFF_H = 0x10` d'abord, puis sommeil, prescaler 121, réveil avec auto-incrément (`MODE1 = 0x20`), 500 µs, `RESTART` | Le PCA9685 garde les sorties d'une exécution précédente : rien ne doit bouger pendant la reconfiguration ; l'auto-incrément est requis par l'écriture multi-canaux. `ALLCALL` reste désactivé comme chez Freenove |
| 4 | Formule d'angle Freenove tronquée (`int()`) | Impulsion arrondie au µs (`ServoCalibration::pulse_for`) | Écart < 1 µs, inférieur à un pas PWM (4,9 µs) |
| 5 | Vitesse nulle = frein | Un `Speed` non nul dont le duty arrondi vaut 0 freine aussi | « Puissance nulle = frein » appliqué au registre réel |
| 6 | `PixelFormat::Yuv420` prévu (vision future) | `rpicam_args` le refuse (`PortError::InvalidData`) | Le pas de ligne (stride) de la sortie brute de `rpicam-vid` reste à vérifier sur cible |
| 7 | `board.pcb_version` obligatoire | `HardwareConfig` n'a pas de `Default` ; `HardwareConfig::freenove(pcb_version)` ; en TOML seul `board.pcb_version` est obligatoire | Version non détectable par logiciel (`materiel.md` § 5) |
| 8 | Anti-rebond IR non précisé | Vote majoritaire sur un nombre impair d'échantillons par lecture (`line.samples`, 3) ; entrées en tirage vers le bas comme `gpiozero` | Pas de thread de fond ; rejette un parasite isolé |
| 9 | Timeout ultrason dérivé de la portée | Deux attentes : début d'écho ≤ `echo_start_timeout` (5 ms, **à mesurer**), puis fin d'écho ≤ timeout de portée (17,5 ms) | Distinguer « pas d'écho » et « écho trop long » ; budget borné |
| 10 | Présence de `rpicam-vid` vérifiée au démarrage | Vérifiée à `Camera::start` (erreur `Communication` si l'exécutable manque), pas au `build` | La caméra est démarrée par le binaire, après construction |
| 11 | `rpicam-vid` MJPEG sur stdout | Arguments : `--nopreview --timeout 0 --codec mjpeg --flush …` ; stderr ignoré | `--flush` réduit la latence du tube ; un stderr non lu finirait par bloquer le processus |
| 12 | — | Chaque conversion ADS7830 est une seule transaction I²C (écriture de la commande, start répété, lecture), comme `read_byte_data` SMBus chez Freenove | Aucune transaction d'un autre adaptateur ne peut s'intercaler entre la commande et son résultat sur le bus partagé |
| 13 | — | `PcaServo` n'a **pas** de `Drop` qui relâche le servo | Une tête qui garde sa position est sans danger ; relâchée, elle retomberait sous son poids. `Rover::shutdown` centre puis relâche la tête ; l'arrêt d'urgence coupe toutes les sorties |
| 14 | — | Attentes de fronts de l'ultrason bornées par une échéance unique ; purge des fronts en attente limitée à 64 | Une ligne d'écho bruitée ne peut pas bloquer le cycle de contrôle au-delà du timeout |

Compilation croisée : `cargo check --target aarch64-unknown-linux-gnu --workspace` n'a pas pu
être exécuté dans l'environnement de développement (téléchargement de la bibliothèque standard
de la cible refusé par le proxy réseau, constaté à nouveau à l'étape du binaire) ; à faire avec
`cross` (ADR 0006). Aucune dépendance du workspace n'a de code C à compiler (pas de `cc` ni de
`pkg-config` dans `cargo tree --target aarch64-unknown-linux-gnu`).

### 3.2 Écarts d'implémentation de `terrarover-remote`

Écarts entre la conception (ADR 0009, § 4, § 7.2, § 10) et le code ; le protocole relevé est
détaillé dans [protocole-freenove.md](protocole-freenove.md) (§ 7 pour les écarts avec le
serveur Python).

| # | Conception | Implémentation | Raison |
|---|---|---|---|
| 1 | `parse_line(&str) -> Result<Option<Command>, ProtocolError>` pur | **Retirée de l'API publique** (simple utilitaire de test) au profit de `Session::handle_line` (`Session` : état d'une connexion, position de la tête, abonnements) ; `parse_message` (rend un `Message` : commande, servo, demande de télémétrie) reste pure | `CMD_SERVO` ne déplace qu'un servo alors que `Command::PointHead` porte les deux axes : une analyse sans état devrait inventer l'autre axe (le centrer), ce qui ferait sauter la tête ; les demandes de télémétrie (`CMD_POWER`, `CMD_SONIC`…) ne sont pas des `Command` |
| 2 | `encode_event(&RoverEvent) -> Option<String>` | Conservée (tous les rapports) ; le serveur utilise `Session::encode_event`, qui n'envoie que les rapports demandés. Le résultat peut contenir plusieurs lignes | Le client demande explicitement la batterie et les capteurs |
| 3 | `LinkLost` au timeout de lecture | Lecture avec délai court (période de contrôle) pour l'arrêt et la télémétrie ; `LinkLost` à la déconnexion, sur erreur d'E/S, quand le keepalive TCP déclare la connexion morte (`freenove::keepalive`, `TcpKeepalive`, `rustix::net`, Linux seulement : `SO_KEEPALIVE` avec `keepalive_idle` 2 s, `keepalive_interval` 1 s, `keepalive_count` 3, et `TCP_USER_TIMEOUT` égal au délai total, soit ≈ 5 s même avec de la télémétrie non acquittée) ou après `remote.idle_timeout` (75 s) de silence. **ADR 0014** | Le client Freenove reste muet pendant l'appui d'une touche et n'interroge la batterie que toutes les 60 s ; le keepalive détecte en quelques secondes une connexion à demi ouverte (client disparu sans FIN) |
| 4 | — | `LinkLost` **et** `Stop` réessayés tant que la file est pleine (abandon seulement si la boucle de contrôle a disparu ou à l'arrêt) ; les autres commandes sont abandonnées si la file est pleine (ADR 0014) | Le client n'envoie ces ordres qu'une fois : les perdre laisserait rouler le rover |
| 5 | Valeurs converties à la frontière | Valeurs hors plage **refusées** (pas de saturation) ; `CMD_MOTOR#0#0#0#0` → `Command::Stop` ; `CMD_M_MOTOR` (roues mecanum) → mélange Freenove, saturation par roue, moyenne par côté → `DriveCommand::Wheels` (translation latérale pure et `M_Stop` → `Command::Stop`) ; `CMD_CAR_ROTATE` → idem si `vitesse2 = 0`, sinon `Command::Stop` ; ni `CMD_MOTOR` ni `CMD_M_MOTOR` ne reçoivent le facteur 0,8 du serveur Freenove, la vitesse est bornée par `max_speed` ([protocole-freenove.md](protocole-freenove.md) § 2.2, § 7) | Sûreté : un ordre mal formé ne fait pas bouger le rover, un ordre que des roues classiques ne peuvent pas réaliser l'arrête ; le client PC démarre en mode mecanum et pilote le rover sans réglage (décision de l'utilisateur, 2026-12-07) |
| 6 | Un client à la fois | Connexion supplémentaire acceptée puis fermée aussitôt ; tampon de ligne borné (`LineBuffer`, 1024 octets) | Comportement Freenove ; mémoire bornée face à un client sans `\n` |
| 7 | `video_server` diffuse `latest_frame()` | Démarre la caméra à la connexion du client vidéo et l'arrête à sa déconnexion (`VideoServerConfig::capture`) ; détection de déconnexion par lecture avec délai | Comme le serveur Python : `rpicam-vid` ne consomme du CPU que si quelqu'un regarde |
| 8 | — | `ServerHandle` (RAII) : arrêt par drapeau relu au moins à chaque intervalle de scrutation, `join` borné par le délai d'écriture ; threads réseau à pile de 256 Kio | Aucun thread ne bloque l'arrêt indéfiniment (ADR 0003) |
| 9 | Nom `FreenoveRemoteServer` dans `remote::freenove` | Type défini dans `freenove::command_server`, réexporté par `freenove` et à la racine du crate | Un module par serveur, comme l'arborescence |
| 10 | — (ADR 0015 § 7, § 8) | `remote::arbiter` : `RemoteArbiter` (Freenove suspendu pendant une session TRP et `remote.resume_delay` après) partagé par les deux serveurs Freenove (`with_arbiter`) ; chaque commande Freenove est mise en file **sous le verrou de l'arbitre** (`with_freenove`), `Stop` et `LinkLost` compris (abandonnés dès qu'une session TRP a la main) ; clients fermés et nouvelles connexions refusées tant que Freenove est suspendu. `remote::camera::SharedCamera` : caméra à compteur d'utilisateurs (`CameraUse`, RAII), démarrée par le premier, arrêtée par le dernier ; `VideoServer::bind` prend un `Arc<SharedCamera>` ; la session de commande TRP tiendra un `TrpLease` (RAII) : Freenove ne peut pas rester suspendu après la fin ou la panique de la session | Une commande Freenove ne peut pas passer après le `Stop` de la session TRP ; un `LinkLost` Freenove tardif ne freine pas le rover piloté au navigateur ; la caméra n'est pas arrêtée sous les pieds de la vidéo TRP |
| 11 | — (ADR 0015 § 1, § 2, § 9) | `remote::web` : `WebServer` (thread `remote-web`) traite **une connexion à la fois**, chaque lecture et écriture passant par un `DeadlineStream` (`remote::net`) borné par `handshake_timeout` (2 s) : TLS `rustls`, une requête HTTP/1.1 (`httparse`, HTTP/1.1 seul, en-tête ≤ 8 Kio et ≤ 32 champs, `Host`/`Origin` uniques, `GET` seul, aucun octet après l'en-tête), fichier statique (`StaticSite`, en-têtes CSP, `nosniff`, `no-store`) ou montée en WebSocket (`tungstenite` en mode brut, clé et version vérifiées — 426 si la version n'est pas 13 —, messages ≤ 65 535 octets, `Origin` égal à `https://<Host>`), puis poignée de main Noise et `Hello`. Session authentifiée remise par `SessionQueue` (capacité 1) avec sa garde `Occupied` (compteur) ; sinon `Goodbye(Busy)`, `Goodbye(ProtocolError)` (canal du `Hello` ≠ chemin) ou `Goodbye(Shutdown)` (plus de thread de session). Tout échec après la montée en WebSocket (mauvaise clé, silence, message non binaire) : attente par adresse (IPv6 par préfixe /64 ; 1 s doublée jusqu'à 30 s ; 256 entrées au plus). Les utilitaires de socket de `freenove` (`bind_listener`, `prepare_stream`, `is_timeout`, `ServerHandle::spawn`) sont partagés en `pub(crate)` | Un thread de plus seulement ; aucun client, même lent, ne tient le thread plus de 2 s ; le `Welcome` reste au thread de session (typestate `Authenticated`) ; un `takeover` ne libère pas le canal |
| 12 | — (ADR 0015 § 4 à § 8) | `remote::trp` : `TrpControlServer` (thread `remote-trp-ctl`) et `TrpVideoServer` (`remote-trp-video`) servent chacun **une session à la fois**, reçue de `remote-web` ; une session remise avec `takeover` remplace la session en cours (`Goodbye(Replaced)`). Session de commande : `enter_trp` (bail), puis `Stop` réessayé, puis `Welcome` ; `SessionGuard` (RAII) met `LinkLost` en file à **toute** fin de session (panique comprise), avant d'écrire le `Goodbye`, réessai borné au délai de lien (1 s) comme pour les `Stop` ; homme mort armé par un ordre de conduite non nul, désarmé seulement par un relâchement ou un ordre discret effectivement mis en file ; logique `ControlLogic` sans socket ni thread (trame, événement, temps → messages ; requêtes par le port interne `Submit`), testée avec une file factice ; conversions fil ↔ cœur dans `trp::convert`. Session vidéo : caméra partagée (`CameraUse`), dernière image découpée (`terrarover_trp::video`), au plus `max_frame_rate` images/s, images non nouvelles sautées, `Pong` avec état `Other`, délai de lien comme la commande, ni bail ni `LinkLost`. Sockets : délai de poignée de main retiré (`set_deadline(None)`), lecture bornée à `poll_interval` (20 ms), écriture à `write_timeout` (1 s, au-delà : lien perdu) | Logique de session testable sans réseau ; la vidéo ne retarde jamais la commande ; aucune fin de session ne laisse le rover rouler |
| 13 | — (ADR 0015 § 3, § 9, § 10) | Composition si `[trp] enabled` : les secrets sont lus **en tête** de `Runtime::start`, avant tout thread (`runtime::load_trp_secrets`) ; chaque fichier secret (clé, clé privée TLS) est ouvert une seule fois, contrôlé sur ce descripteur (mode 600, dossier non modifiable par d'autres comptes) et lu depuis lui dans une mémoire effacée après usage (`secrets::read_private`, `zeroize`) ; le certificat (public) est lu normalement, puis `tls_config_from_pem`. Ensuite (`runtime::start_trp`) : `remote-web`, `remote-trp-ctl` et, s'il y a une caméra, `remote-trp-video` ; un `ChannelObserver` par adaptateur (`freenove_events`, `trp_events`), pertes comptées par adaptateur ; un allocateur `RequestIds`, réservé aux adaptateurs qui corrèlent (ADR 0016, aujourd'hui la seule session de commande TRP) ; une `SharedCamera` pour les deux serveurs vidéo ; page provisoire (`StaticSite::placeholder`) jusqu'à l'étape 7. À l'arrêt, tous les serveurs sont prévenus avant d'être joints (leurs dernières écritures se chevauchent). `terrarover keygen [--output PATH [--force]]` tire une clé de 32 octets (`getrandom`) et l'écrit dans un fichier temporaire créé en mode 600, synchronisé, puis mis en place d'un seul coup (lien sans écrasement, ou renommage avec `--force`) | Un secret mal protégé ou un certificat invalide arrête le démarrage avec un message clair, sorties coupées, aucun thread lancé ; pas de relecture par chemin entre contrôle et lecture ; une clé n'est jamais lisible par un autre compte ni laissée à moitié écrite |

### 3.3 Écarts d'implémentation du binaire `terrarover`

| # | Conception | Implémentation | Raison |
|---|---|---|---|
| 1 | `src/{main.rs, config.rs, runtime.rs, observers.rs}` | En plus `src/lib.rs` (le paquet est bibliothèque + exécutable) et `src/sim.rs` ; `main.rs` ne garde que la ligne de commande, la composition matérielle et `stop` | Les tests d'intégration (`tests/`) ne peuvent importer qu'une bibliothèque |
| 2 | Exemple TOML du § 12 (`[board]`, `[control]`, clés `_ms`, `_us`…) | Sections `[rover.*]` (`RoverConfig`), `[hardware.*]` (`HardwareConfig`), `[remote]`, `[runtime]`, `[log]` ; clés = noms des champs `serde`, durées en chaînes `"500ms"`, clés inconnues refusées partout | Décision du § 12 : pas de couche de traduction. Fichier de référence : `config/terrarover.example.toml`, vérifié par un test (chargé et égal aux valeurs par défaut) |
| 3 | `[control] loop_watchdog_timeout_ms` | `[runtime] loop_watchdog_timeout`, avec `supervisor_period`, `shutdown_timeout`, `command_queue`, `event_queue` | Le watchdog et les files sont des notions du runtime, absentes de `RoverConfig` |
| 4 | `[remote] command_port`, `video_port` | `command_address`, `video_address` (`SocketAddr`, `0.0.0.0:5000` et `0.0.0.0:8000` par défaut), `video_enabled`, `idle_timeout`, `keepalive_idle`, `keepalive_interval`, `keepalive_count`, `write_timeout`, `max_line_bytes`, `max_frame_rate`, `resume_delay` | Adresse d'écoute configurable (ADR 0009) ; réglages du § 3.2 et des ADR 0014 et 0015 |
| 5 | `[hardware]` obligatoire | Section facultative dans le fichier ; exigée par `run` sans `--sim` ; `stop` dont la configuration est illisible, invalide ou sans `[hardware]` coupe quand même avec le bus et l'adresse de référence (`/dev/i2c-1`, `0x40`) puis sort en erreur (filet de la couche 7 indépendant d'une faute de frappe) ; `run --sim` sans `--config` prend les valeurs par défaut, mais écoute sur `127.0.0.1` (ports 5000 et 8000) au lieu de `0.0.0.0` | Un même format pour la simulation (`config/sim.toml`) et le rover |
| 6 | Thread `main` : signaux | `SignalHandler` (signal-hook, `Signals::pending`) scruté par le thread principal toutes les 100 ms ; pas de thread dédié | Un thread de moins ; un signal reçu pendant le démarrage n'est pas perdu (installé avant les threads) |
| 7 | `join` de tous les threads | Attente de la fin de la boucle de contrôle bornée par `runtime.shutdown_timeout` (2 s) ; au-delà, coupure immédiate, erreur, thread abandonné ; puis superviseur et serveurs arrêtés et joints | Une boucle bloquée ne doit pas empêcher le processus de sortir (systemd enchaîne alors `ExecStopPost`) |
| 8 | Coupure par `cut_all()` en cas de panique | `CutOffGuard` (RAII) dans `Runtime` : `cut_all()` à la destruction du runtime **dans tous les cas**, y compris arrêt normal et échec de démarrage (`Rover::new` en erreur) | « Moteurs coupés en sortie même en cas d'erreur ou de panique » ; état final identique à celui de `terrarover stop` |
| 9 | `Rover` possédé par le thread de contrôle | Construit (et abonné aux observateurs) par le thread appelant, puis déplacé dans le thread `control` | Une erreur d'initialisation est rendue par `Runtime::start` au lieu d'être découverte dans un thread |
| 10 | — | Les serveurs réseau scrutent leur drapeau d'arrêt à la période de contrôle (50 ms) | Même temps de réaction que la boucle |
| 11 | `ChannelObserver` relaie les événements | Un `ChannelObserver` **par adaptateur réseau**, abonné par `Rover::subscribe`, avec son propre filtre (`EventFilter`) : `ChannelObserver::new` utilise `freenove_events` (`Telemetry` et `BatteryLow`, seuls utilisés par le protocole Freenove), `ChannelObserver::with_filter` en choisit un autre (TRP, ADR 0015 § 9) ; pertes comptées et journalisées à l'arrêt | Ne pas remplir la file avec des événements inutiles ; chaque protocole reçoit ce dont il a besoin |
| 12 | Feature `sim` | `sim` **non** activée par défaut (ADR 0002 règle 5) : `cargo run -p terrarover --features sim -- run --sim` ; le binaire de production n'embarque pas la simulation ; `run --sim` compose `SimWorld` (pièce de 4 m × 4 m, ligne, lumière) et un thread `sim-clock` (`ClockPump`) qui fait suivre le temps réel à la `ManualClock` (pas de 2 ms) | Faire tourner le binaire entier sur PC, client Freenove compris, sans alourdir le binaire du Pi ; écoute locale pour ne pas exposer une simulation pilotable au réseau |
| 13 | Dépendance `terrarover-hardware` | Déclarée sans feature par défaut dans le workspace ; le binaire active `linux` uniquement pour les cibles Linux (`[target.'cfg(target_os = "linux")'.dependencies]`) | Le binaire compile hors Linux (simulation seule) |
| 14 | `stop` : « ouvre le bus, écrit `ALL_LED_OFF` » | `PcaEmergencyStop` sur un `I2cdev` neuf (`hardware.board.i2c_bus`, `hardware.pwm.address`), sans reconfigurer la puce | Même chemin que l'arrêt d'urgence (ADR 0007) |
| 15 | `signal-hook`, `toml` (versions non fixées) | `signal-hook` 0.4 (feature `iterator` seule), `toml` 1.x (sans `display`), `tracing-subscriber` 0.3 (`fmt`, `env-filter`, `ansi`) | Dernières versions, fonctionnalités minimales |
| 16 | — | Bannière (`banner`) : art ASCII sur stderr au début de `run` et en tête de `--help` si la sortie est un terminal (couleurs du logo sauf `NO_COLOR` non vide ou `TERM=dumb`, règle appliquée aussi aux journaux) ; sinon une seule ligne (message `tracing` pour `run`) ; `run --no-banner` ; jamais pour `stop` ; commit court embarqué par `build.rs` s'il est disponible | Identifier la version en service sans gêner le journal systemd ni retarder le démarrage (écriture unique, erreurs ignorées, avant les threads) |
| 17 | — (ADR 0015 étape 7) | Page de pilotage intégrée au binaire : `build.rs` pose la cfg `pilot_web` si `crates/terrarover-pilot-web/pkg/` est complet, `pilot_site` l'intègre par `include_bytes!` (`/`, `style.css`, `app.js`, glue JavaScript, module `application/wasm`) ; sinon `StaticSite::placeholder` et un `warn` au démarrage de `[trp]`. `TERRAROVER_REQUIRE_PILOT_WEB=1` (posé par `scripts/package.sh`, transmis à `cross` par `Cross.toml`) fait de l'absence une erreur de compilation | `cargo build` et `cargo test` restent possibles sans chaîne WebAssembly ; le code qui manipule la clé est livré avec le binaire qu'il pilote (aucun fichier à installer ni à altérer sur la carte SD) ; une archive ne part jamais avec la page provisoire |

## 4. Responsabilités des composants

| Composant | Crate / module | Responsabilité |
|---|---|---|
| `Command` | `core::command` | Ordre élémentaire adressé au rover (donnée immuable). Seule porte d'entrée du cœur. |
| `Rover` | `core::rover` | Façade : reçoit les `Command`, exécute un cycle (`tick`) : sûreté → lecture capteurs → mode → gouverneur → actionneurs → événements. Possède les ports. |
| `RoverState` | `core::state` | Machine d'états du rover ; fonction de transition pure. |
| `DriveMode` | `core::modes` | Stratégies de conduite (manuel, évitement, suivi de ligne, suivi de lumière) : calcul pur d'une consigne à partir d'un instantané capteurs. |
| `HeadController` | `core::head` | Tête pan/tilt : limites logicielles, propriétaire courant (opérateur ou mode). |
| `kinematics` | `core::kinematics` | Mélange « arcade » (avance + rotation) → vitesses des 4 roues (patinage). |
| `safety` | `core::safety` | `Deadline` (timeouts de commande et de lien), `SpeedGovernor` (vitesse max, rampe d'accélération, jamais de rampe au freinage), filtre batterie ; `LoopWatchdog`, `Heartbeat` et `TripFlag` utilisés par le runtime et les adaptateurs PCA9685, **hors** `RoverPorts` (§ 9.1). |
| `RoverEvent` / `RoverObserver` | `core::event` | Diffusion des changements d'état, télémétrie, alertes. |
| Ports sortants | `core::ports` | Traits du § 5. |
| `MonotonicClock` | `core::ports::clock` | Implémentation de `Clock` sur `std::time::Instant` (pas de matériel, utilisable partout). |
| `IndicatorObserver` | `core::event` (fichier `event/indicator.rs`, avec `IndicatorPorts`) | **Seul propriétaire** des ports `Buzzer` et `LedStrip` : traduit les événements (états, alertes, demandes opérateur relayées par `RoverEvent::IndicatorRequested`) en signaux ; éteint buzzer et LED en `ShuttingDown` et à son `Drop`. Ses erreurs de port sont journalisées sans effet sur l'état du rover. |
| `Pca9685` | `hardware::chips::pca9685` | Pilote de puce générique `embedded_hal::i2c::I2c` : init 50 Hz, écriture d'un canal, coupure globale. |
| `Ads7830` | `hardware::chips::ads7830` | Pilote de puce générique : lecture d'une voie (8 bits) avec relecture bornée. |
| `PcaDrivetrain` | `hardware::drivetrain` | `Drivetrain` sur PCA9685 (table des canaux, `Speed` → duty ±4095, vitesse nulle = frein, cache des dernières valeurs, invalidé après un déclenchement du `TripFlag` ou une écriture en échec). Relit le `TripFlag` avant chaque écriture et refuse d'écrire s'il est levé. Coupe les moteurs au `Drop`. |
| `PcaServo` | `hardware::servo` | `Servo` sur un canal PCA9685 avec calibrage (centre, sens, bornes). Relit le `TripFlag` avant chaque écriture. Pas de relâchement au `Drop` (la tête garderait sinon mal sa position et retomberait, § 3.1, écart 13). |
| `AdcBattery`, `AdcLightSensor` | `hardware::analog` | `BatteryMonitor` et `LightSensor` sur ADS7830 selon la version du PCB. |
| `HcSr04` | `hardware::ultrasonic` | `DistanceSensor` : impulsion trigger, horodatage noyau des fronts echo (`gpiocdev`), timeout dérivé de la portée, intervalle minimal de 60 ms entre deux déclenchements (dernier résultat rendu entre-temps). |
| `IrLineSensor` | `hardware::line` | `LineSensor` : 3 entrées, polarité configurable, anti-rebond par vote majoritaire. |
| `GpioBuzzer` | `hardware::buzzer` | `Buzzer` sur GPIO17. |
| `SpiWs2812` | `hardware::leds` | `LedStrip` : encodage des bits WS2812 sur SPI, ordre GRB. |
| `RpicamCamera` | `hardware::camera` | `Camera` : processus enfant `rpicam-vid`, découpage MJPEG, dernière image seulement. Arrêt propre (`stop` et `Drop`) : SIGTERM via `rustix`, délai court, puis `kill` + `wait`. |
| `PcaEmergencyStop` | `hardware::emergency` | `EmergencyStop` : descripteur I²C **dédié**, écrit `ALL_LED_OFF_H` (toutes sorties coupées). |
| `SharedI2c` | `hardware::bus` | Mandataire `Arc<Mutex<_>>` implémentant `embedded_hal::i2c::I2c` : un bus, plusieurs adaptateurs, une transaction à la fois (§ 3.1, écart 1). |
| `CdevInput`, `CdevOutput`, `CdevEchoPins` | `hardware::gpio` (feature `linux`) | Lignes `gpiocdev` exposées par les traits `embedded-hal` (IR, buzzer) ou `ultrasonic::EchoPins` (HC-SR04, fronts horodatés) ; refus explicite d'une ligne déjà utilisée (console série sur GPIO14/15). |
| `HardwareConfig` | `hardware::config` | Brochage, adresses et calibrages ; valeurs Freenove par défaut, `pcb_version` obligatoire ; `validate()` (doublons de canaux et de lignes, lignes réservées I²C/SPI, LED seulement avec la carte de connexion v2). |
| `HardwareBuilder` | `hardware::builder` (feature `linux`) | Construit et câble tous les adaptateurs depuis `HardwareConfig` (bus partagé, version du PCB, `TripFlag` transmis aux adaptateurs PCA9685) ; rend `HardwarePorts { rover: RoverPorts, indicators: IndicatorPorts, camera: Option<Arc<dyn Camera>> }`. |
| Adaptateurs simulés | `terrarover-sim` | Un équivalent par port, enregistrant les ordres reçus et rejouant des mesures. |
| `SimWorld` / `SimWorldBuilder` | `sim::world` | Monde 2D (pose du rover, obstacles, ligne) alimentant les capteurs simulés à partir des ordres moteurs. |
| `ManualClock` | `sim::clock` | Horloge avancée à la main par les tests (déterminisme). |
| `FaultInjector` | `sim::fault` | Fait échouer un port à partir du N-ième appel (`fail_from_call`, `fail_always`, `heal`) pour tester la sûreté. |
| `SimDrivetrain`, `SimServo`, `SimEmergencyStop` | `sim::actuators` | Carte PWM simulée (`BoardSnapshot`) reproduisant ce dont dépend la sûreté : cache des canaux moteurs invalidé par `trip_count()` ou après une écriture en échec, écritures refusées tant que le `TripFlag` est levé, coupure qui contourne le cache. |
| `EventRecorder` | `sim::observer` | Observateur de test qui enregistre tous les `RoverEvent`. |
| `protocol` | `remote::freenove::protocol` | Analyse et encodage purs des lignes `CMD_*` (`parse_message`, `encode_event`), `Session` (tête et abonnements d'une connexion, `Session::handle_line`), `LineBuffer` (découpage borné). Voir [protocole-freenove.md](protocole-freenove.md). |
| `FreenoveRemoteServer` | `remote::freenove::command_server` | Serveur TCP de commandes (1 client), traduction `CMD_*` ↔ `Command`/`RoverEvent`, signale la perte de lien (déconnexion, erreur d'E/S, keepalive TCP, `idle_timeout` ; `LinkLost` et `Stop` réessayés, ADR 0014). |
| `VideoServer` | `remote::freenove::video_server` | Envoie la dernière image MJPEG (préfixe longueur `u32` LE) au client vidéo ; utilise la caméra partagée (`SharedCamera`) le temps du client ; fermé pendant une session TRP. |
| `ServerHandle` | `remote::freenove` | Thread d'un serveur ; arrêt par drapeau et `join` (aussi au `Drop`). |
| `RemoteArbiter`, `TrpLease` | `remote::arbiter` | Machine d'états (pattern State) `FreenoveOpen` → `TrpActive` → `Resuming` : quel protocole peut piloter ; `enter_trp` rend un `TrpLease` (RAII) dont la destruction, même par panique, lance le délai de reprise ; partagée par les serveurs (`Arc`, injectée par le runtime). |
| `WebServer` | `remote::web` | Serveur HTTPS du client navigateur : page de pilotage, montée en WebSocket, poignée de main Noise et `Hello`, attente par adresse après un échec ; remet les sessions authentifiées (`NewSession`) par une `SessionQueue` par canal. |
| `SessionQueue`, `SessionInbox`, `Occupied` | `remote::web` | Remise d'une session authentifiée au thread de session (capacité 1) ; `Occupied` (RAII, compteur), créé à la remise et porté par `NewSession`, garde le canal occupé tant qu'une session vit. |
| `TrpControlServer`, `TrpVideoServer` | `remote::trp` | Threads de session TRP : commande (ordres, acquittements, heartbeat, homme mort, événements, bail de l'arbitre) et vidéo (images de la caméra partagée). |
| `ControlLogic` | `remote::trp::control` (privé) | Décisions d'une session de commande sans socket ni thread : trame, événement ou passage du temps → messages à envoyer et fin de session ; requêtes déposées par le port interne `Submit` (file réelle ou factice). |
| `SessionGuard` | `remote::trp` (privé) | Met `LinkLost` en file à sa destruction (RAII), même lors d'une panique : aucune fin de session de commande ne laisse le rover rouler. |
| `DeadlineStream` | `remote::net` | `TcpStream` dont chaque lecture et écriture réarme le délai avec le temps restant avant une échéance globale : une poignée de main TLS, une requête ou un message WebSocket, quel que soit le nombre d'appels système, se termine à l'échéance (slowloris). |
| `SharedCamera`, `CameraUse` | `remote::camera` | Caméra partagée par les serveurs vidéo : démarrée au premier utilisateur, arrêtée au dernier (RAII). |
| `Runtime` | `terrarover::runtime` | Construit le `Rover`, démarre les threads (contrôle, superviseur, réseau), canaux bornés, cadencement de la boucle, battement ; abaisse le `TripFlag` quand un `Resume` est accepté depuis `Halted(LoopStalled)` ; arrêt ordonné ; `cut_all()` à sa destruction. |
| `Supervisor` | `terrarover::runtime` | Surveille le battement ; au déclenchement : lève le `TripFlag`, `cut_all()`, envoie `Command::WatchdogTripped`, puis répète `cut_all()` à chaque période tant que le drapeau est levé. |
| `SignalHandler` | `terrarover::runtime` | Transforme SIGINT/SIGTERM en `Command::Shutdown` (via `Runtime::run_until_signal`). |
| `LogObserver`, `ChannelObserver` | `terrarover::observers` | Journalisation `tracing` ; relais non bloquant des événements vers le thread réseau. |
| `Config` | `terrarover::config` | Fichier TOML (§ 12) : `RoverConfig`, `HardwareConfig`, sections `remote`, `runtime`, `log`. |
| `SimComposition`, `ClockPump` | `terrarover::sim` (feature `sim`) | Composition simulée de `run --sim` (binaire construit avec `--features sim`) ; horloge simulée suivant le temps réel. |
| `Banner`, `Presentation` | `terrarover::banner` | Bannière de démarrage et ligne de version ; choix pur art coloré / art brut / ligne unique selon le terminal, `NO_COLOR` et `TERM`. |
| `stop` (sous-commande) | `terrarover` (`main.rs`) | Coupe toutes les sorties PCA9685 hors processus principal (utilisée par `systemd`). |

## 5. Ports et types du cœur

### 5.1 Diagramme des ports

```mermaid
classDiagram
    direction LR
    class Drivetrain {
        <<trait>>
        +set_wheels(WheelSpeeds) Result
        +brake() Result
        +coast() Result
    }
    class Servo {
        <<trait>>
        +set_angle(Angle) Result
        +release() Result
    }
    class DistanceSensor {
        <<trait>>
        +measure() Result~Option~Distance~~
        +max_range() Distance
    }
    class LineSensor {
        <<trait>>
        +read() Result~LineReading~
    }
    class LightSensor {
        <<trait>>
        +read() Result~LightReading~
    }
    class BatteryMonitor {
        <<trait>>
        +voltage() Result~Voltage~
    }
    class Buzzer {
        <<trait>>
        +set_active(bool) Result
    }
    class LedStrip {
        <<trait>>
        +led_count() usize
        +write(colors) Result
    }
    class Camera {
        <<trait>>
        +start(settings) Result
        +stop() Result
        +latest_frame() Option~Frame~
    }
    class Clock {
        <<trait>>
        +now() Timestamp
    }
    class EmergencyStop {
        <<trait>>
        +cut_all() Result
    }
    class RoverObserver {
        <<trait>>
        +on_event(event)
    }
    class DriveMode {
        <<trait>>
        +kind() ModeKind
        +required_sensors() SensorSet
        +controls_head() bool
        +on_enter(now)
        +step(input) ModeOutput
    }
    class Rover {
        +new(ports, config) Result
        +handle_command(command) Result
        +handle_request(request) Result
        +tick() RoverStatus
        +subscribe(observer)
        +shutdown()
    }
    Rover o-- Drivetrain
    Rover o-- Servo : pan, tilt
    Rover o-- DistanceSensor
    Rover o-- LineSensor
    Rover o-- LightSensor
    Rover o-- BatteryMonitor
    Rover o-- Clock
    Rover o-- EmergencyStop
    Rover o-- RoverObserver : 0..*
    Rover *-- DriveMode : mode actif
    class IndicatorObserver {
        +on_event(event)
    }
    RoverObserver <|.. IndicatorObserver
    IndicatorObserver o-- Buzzer : optionnel, seul propriétaire
    IndicatorObserver o-- LedStrip : optionnel, seul propriétaire
```

`Buzzer` et `LedStrip` ne sont **pas** possédés par `Rover` : seul `IndicatorObserver` les
détient (ADR 0012). `Camera` n'est **pas** possédé par `Rover` : aucun mode actuel n'exploite l'image ; la caméra est
consommée par le serveur vidéo. Un futur mode de vision recevra un `Arc<dyn Camera>` (voir § 11).

### 5.2 Choix transverses

- **Injection** : `Rover` reçoit ses ports en `Box<dyn Trait>` (structure `RoverPorts`) ; les
  pilotes de puces de `terrarover-hardware` sont génériques sur les traits `embedded-hal`
  (ADR 0008).
- **Erreur commune** : tous les ports renvoient `Result<_, PortError>` (ADR 0008). Les adaptateurs
  conservent la cause d'origine dans `source()`.
- **`Send`** : tous les ports actionneurs/capteurs sont `Send` (déplacés dans le thread de
  contrôle) ; `Clock`, `Camera` et `EmergencyStop` sont `Send + Sync` (partagés entre threads).
- **Unités** : aucune primitive nue dans les signatures publiques du cœur.

### 5.3 Unités (`terrarover_core::units`)

Signatures à implémenter ; les corps sont laissés à `rust-senior-developer`.

```rust
//! Strongly typed physical quantities used across the rover domain.

use std::time::Duration;

/// Error returned when a raw value cannot be converted into a unit type.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum UnitError {
    /// The value is NaN or infinite.
    #[error("value is not a finite number")]
    NotFinite,
    /// The value lies outside the accepted range.
    #[error("value {value} is outside the range {min}..={max}")]
    OutOfRange {
        /// Rejected value.
        value: f32,
        /// Inclusive lower bound.
        min: f32,
        /// Inclusive upper bound.
        max: f32,
    },
}

/// Normalized power ratio applied to a wheel or to the whole body, in `-1.0..=1.0`.
///
/// `1.0` is full power forward, `-1.0` full power backward, `0.0` no power.
/// This is a ratio, not a velocity: the kit has no wheel encoders, so the
/// actual ground speed depends on battery voltage, load and surface.
///
/// Newtype pattern: prevents mixing a speed with an angle or a raw duty cycle.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default)]
pub struct Speed(f32);

impl Speed {
    /// No power.
    pub const ZERO: Self = Self(0.0);
    /// Full power forward.
    pub const FULL_FORWARD: Self = Self(1.0);
    /// Full power backward.
    pub const FULL_BACKWARD: Self = Self(-1.0);

    /// Creates a speed, clamping `ratio` into `-1.0..=1.0`; NaN becomes [`Speed::ZERO`].
    pub fn from_ratio_saturating(ratio: f32) -> Self;
    /// Returns the ratio in `-1.0..=1.0`.
    pub fn ratio(self) -> f32;
    /// Returns the absolute value of the ratio.
    pub fn magnitude(self) -> f32;
}

/// Fallible conversion that rejects values outside `-1.0..=1.0`.
impl TryFrom<f32> for Speed {
    type Error = UnitError;
    fn try_from(ratio: f32) -> Result<Self, Self::Error>;
}

/// Angle in degrees, relative to the mechanical center of a servo.
///
/// Convention: `0°` is the mounting center; positive pan turns the head to the
/// left, positive tilt raises it (to be confirmed at calibration, see `docs/materiel.md`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default)]
pub struct Angle(f32);

impl Angle {
    /// The mechanical center.
    pub const CENTER: Self = Self(0.0);
    /// Creates an angle from degrees.
    ///
    /// # Errors
    /// Returns [`UnitError::NotFinite`] if `degrees` is NaN or infinite.
    pub fn from_degrees(degrees: f32) -> Result<Self, UnitError>;
    /// Returns the angle in degrees.
    pub fn degrees(self) -> f32;
    /// Clamps the angle into `[min, max]`.
    pub fn clamp(self, min: Angle, max: Angle) -> Self;
}

/// Distance stored in whole millimeters.
///
/// Millimeters keep `Eq`/`Ord`/`Hash` available and exceed the HC-SR04 resolution (~3 mm).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Distance(u32);

impl Distance {
    /// Creates a distance from millimeters.
    pub const fn from_mm(mm: u32) -> Self;
    /// Creates a distance from centimeters, saturating at `u32::MAX` millimeters
    /// (implemented with `cm.saturating_mul(10)`, never overflows).
    pub const fn from_cm(cm: u32) -> Self;
    /// Returns the distance in millimeters.
    pub const fn as_mm(self) -> u32;
    /// Returns the distance in meters.
    pub fn as_meters(self) -> f32;
}

/// Electric potential stored in whole millivolts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Voltage(u32);

impl Voltage {
    /// Creates a voltage from millivolts.
    pub const fn from_millivolts(mv: u32) -> Self;
    /// Creates a voltage from volts, rounding to the nearest millivolt.
    ///
    /// # Errors
    /// Returns [`UnitError`] if `volts` is negative or not finite.
    pub fn from_volts(volts: f32) -> Result<Self, UnitError>;
    /// Returns the voltage in millivolts.
    pub const fn as_millivolts(self) -> u32;
    /// Returns the voltage in volts.
    pub fn as_volts(self) -> f32;
}

/// Monotonic point in time, measured from an arbitrary origin chosen by the [`Clock`].
///
/// Unlike `std::time::Instant`, it can be built freely, which makes time-based
/// logic deterministic in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp(Duration);

impl Timestamp {
    /// Creates a timestamp from the time elapsed since the clock origin.
    pub const fn from_elapsed(since_origin: Duration) -> Self;
    /// Returns the time elapsed since the clock origin.
    pub const fn elapsed(self) -> Duration;
    /// Returns `self - earlier`, or zero if `earlier` is later than `self`.
    pub fn saturating_since(self, earlier: Timestamp) -> Duration;
    /// Returns `self + delta`, saturating at the maximum representable instant.
    pub fn saturating_add(self, delta: Duration) -> Timestamp;
}

/// 24-bit color, channel order independent (the LED adapter reorders to GRB).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgb {
    /// Red intensity.
    pub r: u8,
    /// Green intensity.
    pub g: u8,
    /// Blue intensity.
    pub b: u8,
}
```

Le rapport cyclique PCA9685 (`Duty`, ±4095, `hardware::drivetrain`), le numéro de canal
(`PwmChannel`, 0–15), la durée haute (`Ticks`, 0–4095), la largeur d'impulsion (`PulseWidth`,
µs), la voie ADC (`AdcChannel`), l'adresse I²C (`I2cAddress`) et la fréquence PWM
(`PwmFrequency`) (`hardware::chips`) sont des newtypes **de `terrarover-hardware`** : ce sont des
détails matériels qui ne doivent pas fuir dans le cœur.

### 5.4 Erreur des ports (`terrarover_core::ports`)

```rust
//! Driven ports: the hardware-agnostic interfaces the domain depends on.

use std::{error::Error, time::Duration};

/// Boxed underlying cause of a [`PortError`].
pub type BoxedCause = Box<dyn Error + Send + Sync + 'static>;

/// Error reported by any driven port.
///
/// Adapters map their own errors (I²C, GPIO, SPI, process) into one of these
/// variants and keep the original error as the `source()`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PortError {
    /// Communication with the device failed (bus error, NACK, I/O error).
    #[error("communication with {device} failed")]
    Communication {
        /// Human-readable device name, e.g. `"pca9685"`.
        device: &'static str,
        /// Underlying cause.
        #[source]
        cause: BoxedCause,
    },
    /// The device did not answer in time.
    #[error("{device} did not answer within {timeout:?}")]
    Timeout {
        /// Human-readable device name.
        device: &'static str,
        /// Time waited before giving up.
        timeout: Duration,
    },
    /// The device returned inconsistent data (e.g. unstable ADC readings).
    #[error("{device} returned invalid data: {reason}")]
    InvalidData {
        /// Human-readable device name.
        device: &'static str,
        /// Short explanation.
        reason: &'static str,
    },
    /// The device is not available (not started, already released, process exited).
    #[error("{device} is unavailable")]
    Unavailable {
        /// Human-readable device name.
        device: &'static str,
    },
}
```

### 5.5 Ports actionneurs

```rust
use crate::units::{Angle, Rgb, Speed};

/// Power applied to each of the four wheels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WheelSpeeds {
    /// Front-left wheel.
    pub front_left: Speed,
    /// Rear-left wheel.
    pub rear_left: Speed,
    /// Front-right wheel.
    pub front_right: Speed,
    /// Rear-right wheel.
    pub rear_right: Speed,
}

impl WheelSpeeds {
    /// All wheels unpowered.
    pub const STOPPED: Self;
    /// Same speed for both wheels of each side (skid-steer drive).
    pub const fn sides(left: Speed, right: Speed) -> Self;
}

/// Four-wheel drive train.
///
/// Implementations must be safe by default: dropping an implementation that
/// controls real motors must stop them (RAII).
pub trait Drivetrain: Send {
    /// Applies a power ratio to each wheel.
    ///
    /// A zero speed **brakes** that wheel (both H-bridge inputs at full duty,
    /// as the Freenove reference does); it never leaves the wheel free-wheeling.
    /// Use [`Drivetrain::coast`] to release the wheels.
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered to the motors.
    fn set_wheels(&mut self, speeds: WheelSpeeds) -> Result<(), PortError>;

    /// Actively brakes every wheel (both H-bridge inputs high).
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered to the motors.
    fn brake(&mut self) -> Result<(), PortError>;

    /// Removes power from every wheel (both H-bridge inputs low, free-wheeling).
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered to the motors.
    fn coast(&mut self) -> Result<(), PortError>;
}

/// Single hobby servo.
///
/// Calibration (center pulse, direction, pulse limits) belongs to the adapter:
/// callers only deal with [`Angle`] relative to the mechanical center.
pub trait Servo: Send {
    /// Moves the servo to `angle`. Out-of-range angles are clamped by the adapter
    /// to its calibrated mechanical limits.
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered.
    fn set_angle(&mut self, angle: Angle) -> Result<(), PortError>;

    /// Stops sending pulses so the servo no longer holds its position.
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered.
    fn release(&mut self) -> Result<(), PortError>;
}

/// On/off sound emitter.
pub trait Buzzer: Send {
    /// Turns the buzzer on (`true`) or off (`false`).
    ///
    /// # Errors
    /// Returns [`PortError`] if the output could not be driven.
    fn set_active(&mut self, active: bool) -> Result<(), PortError>;
}

/// Addressable RGB LED strip.
pub trait LedStrip: Send {
    /// Number of LEDs in the strip.
    fn led_count(&self) -> usize;

    /// Displays `colors`; extra entries are ignored, missing ones are turned off.
    ///
    /// # Errors
    /// Returns [`PortError`] if the frame could not be sent.
    fn write(&mut self, colors: &[Rgb]) -> Result<(), PortError>;
}

/// Last-resort actuator cut-off, independent from the control loop.
///
/// Implementations must use a path that does not share locks or handles with
/// the regular actuator adapters, so that it still works if the control thread
/// is stuck while holding them.
pub trait EmergencyStop: Send + Sync {
    /// Removes power from every actuator (motors and servos). Idempotent.
    ///
    /// # Errors
    /// Returns [`PortError`] if the cut-off command could not be delivered.
    fn cut_all(&self) -> Result<(), PortError>;
}
```

### 5.6 Ports capteurs, caméra et horloge

```rust
use std::sync::Arc;
use crate::units::{Distance, Timestamp, Voltage};

/// Range finder (ultrasonic on the reference kit).
pub trait DistanceSensor: Send {
    /// Performs one measurement, blocking at most for the echo timeout
    /// derived from [`DistanceSensor::max_range`].
    ///
    /// Returns `Ok(None)` when no echo was received within range.
    ///
    /// # Errors
    /// Returns [`PortError`] on I/O failure, not on a missing echo.
    fn measure(&mut self) -> Result<Option<Distance>, PortError>;

    /// Largest distance the sensor reports.
    fn max_range(&self) -> Distance;
}

/// State of the three line-tracking sensors; `true` means "line detected".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LineReading {
    /// Left sensor.
    pub left: bool,
    /// Center sensor.
    pub center: bool,
    /// Right sensor.
    pub right: bool,
}

/// Line-tracking sensor array.
pub trait LineSensor: Send {
    /// Reads the debounced state of the three sensors.
    ///
    /// # Errors
    /// Returns [`PortError`] if the inputs could not be read.
    fn read(&mut self) -> Result<LineReading, PortError>;
}

/// Output of the two light sensors; a higher voltage means more light
/// (to be confirmed, see `docs/materiel.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LightReading {
    /// Left photoresistor.
    pub left: Voltage,
    /// Right photoresistor.
    pub right: Voltage,
}

/// Pair of light sensors used by the light-following mode.
pub trait LightSensor: Send {
    /// Reads both sensors.
    ///
    /// # Errors
    /// Returns [`PortError`] if the converter could not be read.
    fn read(&mut self) -> Result<LightReading, PortError>;
}

/// Battery voltage probe.
pub trait BatteryMonitor: Send {
    /// Returns the instantaneous battery voltage (unfiltered: motor current
    /// causes sag, filtering is done by the domain).
    ///
    /// # Errors
    /// Returns [`PortError`] if the converter could not be read.
    fn voltage(&mut self) -> Result<Voltage, PortError>;
}

/// Encoding of a camera frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PixelFormat {
    /// One JPEG image per frame.
    Mjpeg,
    /// Planar YUV 4:2:0 (the Y plane is a ready-to-use grayscale image).
    Yuv420,
}

/// Requested capture settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraSettings {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Target frame rate.
    pub frames_per_second: u32,
    /// Output encoding.
    pub format: PixelFormat,
    /// Mirror horizontally.
    pub horizontal_flip: bool,
    /// Mirror vertically.
    pub vertical_flip: bool,
}

/// Captured image. Cloning is cheap: pixel data is shared.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Monotonically increasing frame number, used to detect dropped frames.
    pub sequence: u64,
    /// Capture time according to the rover clock.
    pub captured_at: Timestamp,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Encoding of `data`.
    pub format: PixelFormat,
    /// Encoded bytes.
    pub data: Arc<[u8]>,
}

/// Video source keeping only the most recent frame (bounded memory).
///
/// Methods take `&self` so that one camera can be shared between threads
/// (e.g. video streaming and a future vision mode) behind an `Arc`.
pub trait Camera: Send + Sync {
    /// Starts capturing with `settings`, restarting the capture if already running.
    ///
    /// # Errors
    /// Returns [`PortError`] if the capture could not be started.
    fn start(&self, settings: &CameraSettings) -> Result<(), PortError>;

    /// Stops capturing and releases the sensor.
    ///
    /// # Errors
    /// Returns [`PortError`] if the capture could not be stopped cleanly.
    fn stop(&self) -> Result<(), PortError>;

    /// Returns the most recent frame without blocking, or `None` if none was captured yet.
    fn latest_frame(&self) -> Option<Frame>;
}

/// Monotonic time source. Injected so that every time-based rule is testable.
pub trait Clock: Send + Sync {
    /// Returns the current monotonic time.
    fn now(&self) -> Timestamp;
}
```

### 5.7 Commandes, événements et observateurs

```rust
use crate::{ports::WheelSpeeds, state::RoverState, units::*};

/// Driving mode selectable by the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModeKind {
    /// Operator drives directly.
    Manual,
    /// Cruise and steer away from obstacles using the range finder.
    ObstacleAvoidance,
    /// Follow a dark line with the IR sensors.
    LineFollowing,
    /// Steer towards the brighter side using the photoresistors.
    LightFollowing,
}

/// Body-level driving request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DriveCommand {
    /// Forward/backward power plus rotation power, mixed by `kinematics::mix_arcade`.
    Arcade {
        /// Forward (positive) or backward (negative) power.
        throttle: Speed,
        /// Counter-clockwise (positive) or clockwise (negative) rotation power.
        turn: Speed,
    },
    /// Direct per-wheel control (used by the Freenove protocol).
    Wheels(WheelSpeeds),
}

/// Pan/tilt orientation of the sensor head.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HeadPose {
    /// Horizontal angle.
    pub pan: Angle,
    /// Vertical angle.
    pub tilt: Angle,
}

/// Request sent to the rover by any driving adapter (Command pattern).
///
/// Commands are plain data: they can be queued, sent across threads, logged
/// and replayed in tests.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// Drive. Switches to [`ModeKind::Manual`] when the rover is idle or in an
    /// autonomous mode: the operator always takes over.
    Drive(DriveCommand),
    /// Stop driving and return to idle.
    Stop,
    /// Switch to the given mode.
    SetMode(ModeKind),
    /// Orient the head (only honoured when the operator owns the head).
    PointHead(HeadPose),
    /// Turn the buzzer on or off (relayed to the indicator observer
    /// through [`RoverEvent::IndicatorRequested`]).
    SetBuzzer(bool),
    /// Set every LED to one color (relayed like [`Command::SetBuzzer`]).
    SetLeds(Rgb),
    /// Proof of life from the operator; refreshes the link deadline.
    Heartbeat,
    /// The operator link was lost (emitted by the remote adapter).
    LinkLost,
    /// The loop watchdog cut the actuators (sent by the runtime supervisor on
    /// the regular command channel); leads to `Halted(LoopStalled)`.
    WatchdogTripped,
    /// Immediately halt everything until [`Command::Resume`].
    EmergencyStop,
    /// Leave the halted state if the halt cause has cleared.
    Resume,
    /// Bring the rover to a safe state and end the control loop.
    Shutdown,
}

/// Why a command was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CommandRejected {
    /// The command is not valid in the current state.
    #[error("command not allowed in the current state")]
    NotAllowedInState,
    /// The active mode currently owns the head.
    #[error("the head is controlled by the active mode")]
    HeadBusy,
    /// The halt cause is still present.
    #[error("the halt cause has not cleared")]
    HaltCauseActive,
}

/// Correlation identifier of a request (Newtype). Only `RequestIds::next`
/// creates one (ADR 0016).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(NonZeroU64);

impl RequestId {
    /// Raw value, for logs and wire formats.
    pub const fn get(self) -> u64;
}

/// Allocator of unique identifiers, shared through an `Arc` to be injected by
/// the composition root with its first consumer (step 5 of ADR 0015; lock-free
/// counter).
#[derive(Debug, Default)]
pub struct RequestIds(AtomicU64);

impl RequestIds {
    pub const fn new() -> Self;
    pub fn next(&self) -> RequestId;
}

/// What travels on the command channel: a command plus an optional
/// correlation identifier (`None`: nobody waits for the outcome).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: Option<RequestId>,
    pub command: Command,
}

impl Request {
    pub const fn correlated(id: RequestId, command: Command) -> Self;
}

impl From<Command> for Request { /* anonymous request */ }

/// Reason for a safety intervention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SafetyTrip {
    /// No fresh drive command within the manual command timeout.
    CommandTimeout,
    /// No command or heartbeat within the link timeout.
    LinkTimeout,
    /// The control loop missed its heartbeat (reported once
    /// [`Command::WatchdogTripped`] is processed).
    LoopStalled,
    /// Filtered battery voltage under the critical threshold.
    BatteryCritical,
}

/// Periodic snapshot for operators and logs.
#[derive(Debug, Clone, PartialEq)]
pub struct Telemetry {
    /// Time of the snapshot.
    pub at: Timestamp,
    /// Current state.
    pub state: RoverState,
    /// Filtered battery voltage, if known.
    pub battery: Option<Voltage>,
    /// Last distance measured, if any.
    pub distance: Option<Distance>,
    /// Last line reading, if any.
    pub line: Option<LineReading>,
    /// Last light reading, if any.
    pub light: Option<LightReading>,
    /// Wheel powers actually applied.
    pub wheels: WheelSpeeds,
}

/// Something noteworthy that happened inside the rover.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RoverEvent {
    /// The state machine changed state.
    StateChanged {
        /// Previous state.
        from: RoverState,
        /// New state.
        to: RoverState,
        /// Time of the transition.
        at: Timestamp,
    },
    /// Periodic telemetry (throttled by configuration).
    Telemetry(Telemetry),
    /// Filtered battery voltage under the warning threshold.
    BatteryLow(Voltage),
    /// A command was refused.
    CommandRejected {
        /// The refused command.
        command: Command,
        /// Why it was refused.
        reason: CommandRejected,
    },
    /// Outcome of a request that carried an identifier (ADR 0016); published
    /// after `CommandRejected` when the request was refused.
    CommandOutcome {
        /// Identifier of the request.
        id: RequestId,
        /// Result of the state machine.
        result: Result<(), CommandRejected>,
    },
    /// A safety rule intervened.
    SafetyTripped(SafetyTrip),
    /// The operator asked for an indicator change; handled by the indicator observer.
    IndicatorRequested(IndicatorRequest),
}

/// Operator request for an indicator, forwarded unchanged to observers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum IndicatorRequest {
    /// Buzzer on (`true`) or off (`false`).
    Buzzer(bool),
    /// Every LED set to this color.
    Leds(Rgb),
}

/// Receives rover events (Observer pattern).
///
/// Called synchronously from the control loop: implementations must return
/// quickly and never block (forward to a bounded channel with `try_send` if needed).
pub trait RoverObserver: Send {
    /// Handles one event.
    fn on_event(&mut self, event: &RoverEvent);
}
```

### 5.8 Stratégie de conduite (`terrarover_core::modes`)

```rust
use crate::{command::{DriveCommand, HeadPose, ModeKind}, ports::*, units::*};

/// Which sensors a mode needs on each step; the rover reads only those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SensorSet {
    /// Range finder.
    pub distance: bool,
    /// Line-tracking array.
    pub line: bool,
    /// Photoresistors.
    pub light: bool,
}

/// Sensor values read during the current tick (`None` = not requested or read failed).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SensorSnapshot {
    /// Range finder result; `Some(None)` means "measured, no echo".
    pub distance: Option<Option<Distance>>,
    /// Line-tracking result.
    pub line: Option<LineReading>,
    /// Photoresistor result.
    pub light: Option<LightReading>,
}

/// Everything a mode may look at to decide; it never touches ports directly.
#[derive(Debug, Clone, Copy)]
pub struct ModeInput<'a> {
    /// Current time.
    pub now: Timestamp,
    /// Sensors read this tick.
    pub sensors: &'a SensorSnapshot,
    /// Last commanded head pose.
    pub head: HeadPose,
    /// Latest operator drive command with its reception time (manual mode).
    pub operator: Option<(DriveCommand, Timestamp)>,
}

/// Actuator intent produced by a mode, before the safety governor.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ModeOutput {
    /// Requested wheel powers.
    pub wheels: WheelSpeeds,
    /// Requested head pose; `None` keeps the current pose.
    pub head: Option<HeadPose>,
}

/// Driving behaviour (Strategy pattern). Implementations are pure computations:
/// no I/O, no sleeping, time comes from [`ModeInput::now`].
pub trait DriveMode: Send {
    /// Identifies the mode.
    fn kind(&self) -> ModeKind;

    /// Sensors to read before each [`DriveMode::step`].
    fn required_sensors(&self) -> SensorSet;

    /// Whether this mode drives the head (operator `PointHead` commands are then rejected).
    fn controls_head(&self) -> bool {
        false
    }

    /// Called once when the mode becomes active, to reset internal timers.
    fn on_enter(&mut self, now: Timestamp) {
        let _ = now;
    }

    /// Computes the next actuator intent.
    fn step(&mut self, input: &ModeInput<'_>) -> ModeOutput;
}
```

Implémentations prévues (module `core::modes`), paramètres initiaux repris du code Freenove et
normalisés (`duty / 4095`) puis exposés en configuration :

| Stratégie | Capteurs | Tête | Comportement |
|---|---|---|---|
| `ManualMode` | aucun | opérateur | Applique la dernière `DriveCommand` ; vitesse nulle si absente. Le timeout est géré par `safety`, pas par le mode. |
| `ObstacleAvoidanceMode` | distance | mode | Balaye la tête (−60°, 0°, +60°) avec temps de stabilisation, mémorise les 3 distances, avance lentement ou contourne selon des seuils (30/20/10 cm). Sans mesure valide : arrêt. |
| `LineFollowingMode` | ligne | opérateur | Table de décision gauche/centre/droite ; ligne perdue : conserve la dernière consigne pendant `line_lost_timeout`, puis arrêt ; 3 capteurs actifs : arrêt. Écart assumé vis-à-vis de Freenove : le virage **serré** est donné quand un capteur extérieur voit la ligne **seul** (ligne la plus éloignée du centre), le virage normal pour « extérieur + centre ». |
| `LightFollowingMode` | lumière | opérateur | Tourne vers la photorésistance la plus éclairée, s'arrête si l'écart est sous un seuil. Seuils en `Voltage`, dépendants de la version du PCB. |

La fabrique `modes::create(kind, &ModesConfig) -> Box<dyn DriveMode>` instancie la stratégie.

Précisions d'implémentation (`core::modes::obstacle`) : balayage centre → gauche → centre →
droite (`scan_angle` = 60°, `settle_time` = 200 ms par position) ; une mesure n'est retenue
qu'après le temps de stabilisation, une absence d'écho vaut « dégagé ». Décision : centre
< 10 cm → recul ; centre < 30 cm → rotation sur place vers le côté le plus dégagé ; gauche
(resp. droite) < 20 cm → rotation vers la droite (resp. la gauche) ; sinon avance lente.
`LightFollowingMode` ne fait que tourner sur place (pas d'avance), conformément au tableau.

### 5.9 Façade `Rover` (`terrarover_core::rover`)

```rust
use std::sync::Arc;

/// Every port the rover needs, injected at construction.
pub struct RoverPorts {
    /// Four-wheel drive train.
    pub drivetrain: Box<dyn Drivetrain>,
    /// Horizontal head servo.
    pub pan: Box<dyn Servo>,
    /// Vertical head servo.
    pub tilt: Box<dyn Servo>,
    /// Range finder.
    pub distance: Box<dyn DistanceSensor>,
    /// Line-tracking array.
    pub line: Box<dyn LineSensor>,
    /// Photoresistors.
    pub light: Box<dyn LightSensor>,
    /// Battery probe.
    pub battery: Box<dyn BatteryMonitor>,
    /// Independent actuator cut-off.
    pub emergency: Arc<dyn EmergencyStop>,
    /// Time source.
    pub clock: Arc<dyn Clock>,
}

/// Summary returned by each tick, used by the runtime to decide whether to continue.
#[derive(Debug, Clone, PartialEq)]
pub struct RoverStatus {
    /// State after the tick.
    pub state: RoverState,
    /// `true` once the rover has completed [`Command::Shutdown`].
    pub finished: bool,
}

/// Error raised while building the rover.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RoverError {
    /// The configuration is inconsistent.
    #[error("invalid configuration: {0}")]
    InvalidConfig(&'static str),
    /// Initial safe positioning of the actuators failed.
    #[error("actuator initialisation failed")]
    Init(#[source] PortError),
}

/// Application facade of the rover: the single entry point used by the runtime.
///
/// Facade pattern: hides ports, state machine, modes and safety rules behind
/// `handle_command` (`handle_request` for correlated requests) / `tick`. Owns
/// its ports; dropping it brakes the motors (RAII).
pub struct Rover { /* private fields */ }

impl Rover {
    /// Builds the rover, brakes the motors and centers the head.
    ///
    /// # Errors
    /// Returns [`RoverError`] if the configuration is invalid or the actuators
    /// cannot be put in a safe position.
    pub fn new(ports: RoverPorts, config: RoverConfig) -> Result<Self, RoverError>;

    /// Registers an observer notified of every [`RoverEvent`].
    pub fn subscribe(&mut self, observer: Box<dyn RoverObserver>);

    /// Applies a command immediately to the state machine and to the stored
    /// intents (drive, head, mode). Does not write to the actuators: writes
    /// happen in [`Rover::tick`], which the runtime calls right after draining
    /// the command channel. Indicator commands become
    /// [`RoverEvent::IndicatorRequested`].
    ///
    /// Single exception: `Resume` from `Halted(Fault)` performs a test
    /// `brake()` (a safe write) to check that the fault has cleared.
    ///
    /// # Errors
    /// Returns [`CommandRejected`] if the command is not allowed now; a
    /// [`RoverEvent::CommandRejected`] is emitted as well.
    pub fn handle_command(&mut self, command: Command) -> Result<(), CommandRejected>;

    /// Like `handle_command`, then publishes `RoverEvent::CommandOutcome` if
    /// the request carries an identifier (ADR 0016). Used by the control loop.
    ///
    /// # Errors
    /// Same as `handle_command`.
    pub fn handle_request(&mut self, request: Request) -> Result<(), CommandRejected>;

    /// Runs one control cycle. Never fails: port errors become state transitions
    /// (`Halted(Fault)`) and events.
    pub fn tick(&mut self) -> RoverStatus;

    /// Current state.
    pub fn state(&self) -> RoverState;

    /// Wheel powers last written to the drive train (tests, telemetry).
    pub fn applied_wheels(&self) -> WheelSpeeds;

    /// Current head target (clamped to the software limits).
    pub fn head_target(&self) -> HeadPose;

    /// Brakes, centers then releases the head, and emits the transition to
    /// `ShuttingDown` (the indicator observer turns buzzer and LEDs off).
    /// Idempotent; also invoked by `Drop` on a best-effort basis.
    pub fn shutdown(&mut self);
}
```

## 6. Ressources partagées : la tête pan/tilt

D'après le code Freenove, le télémètre est solidaire du servo pan (voir `materiel.md` § 4.3). La
tête a donc un **propriétaire unique à chaque instant**, géré par `HeadController` :

- si le mode actif répond `controls_head() == true` (évitement d'obstacles), il pilote la tête et
  les `Command::PointHead` sont rejetées (`CommandRejected::HeadBusy`) ;
- sinon l'opérateur la pilote ; en quittant un mode propriétaire, la tête revient au centre ;
- `HeadController` applique des limites logicielles (`HeadLimits`) en plus du calibrage de
  l'adaptateur.

## 7. Flux de données

### 7.1 Cycle de contrôle (`tick`, période nominale 50 ms)

```mermaid
sequenceDiagram
    autonumber
    participant RT as runtime (thread contrôle)
    participant RV as Rover
    participant SF as safety
    participant MD as DriveMode actif
    participant SN as Ports capteurs
    participant AC as Ports actionneurs
    participant OB as RoverObserver

    RT->>RV: handle_request(req) pour chaque Request reçue
    RT->>RV: tick()
    RV->>SF: vérifier Deadline commande/lien, batterie
    alt règle de sûreté déclenchée
        SF-->>RV: SafetyTrip
        RV->>AC: brake()
        RV->>OB: SafetyTripped, StateChanged
    else état Active(mode)
        RV->>SN: lire uniquement required_sensors()
        SN-->>RV: SensorSnapshot
        RV->>MD: step(ModeInput)
        MD-->>RV: ModeOutput
        RV->>SF: SpeedGovernor.limit(ModeOutput)
        RV->>AC: set_wheels(), set_angle()
        RV->>OB: Telemetry (limitée en fréquence)
    end
    RV-->>RT: RoverStatus
    RT->>RT: heartbeat.beat(now) puis attente de l'échéance suivante
```

Règles du cycle :

- **Lecture paresseuse** : seuls les capteurs requis par le mode sont lus (une mesure ultrason
  coûte jusqu'à ~20 ms). La batterie est lue à part, toutes les `battery_period` (1 s).
  L'intervalle minimal du HC-SR04 (≈ 60 ms, `materiel.md` § 6) dépasse la période de 50 ms :
  `HcSr04` ne redéclenche pas avant ce délai.
- **Erreurs capteurs** : une lecture en échec donne `None` dans l'instantané ; au-delà de
  `max_consecutive_sensor_errors` (3), transition vers `Halted(Fault)`.
- **Erreurs actionneurs** : immédiatement `Halted(Fault)`, tentative de `brake()`, puis
  `EmergencyStop::cut_all()` si le freinage échoue.
- **Gouverneur** : vitesse maximale, rampe d'accélération ; **le freinage et l'arrêt ne sont
  jamais ralentis par la rampe**.
- **Vitesse nulle = frein** : une roue à `Speed::ZERO` est freinée (les deux canaux à 4095,
  comme Freenove), jamais laissée en roue libre ; seule la coupure d'urgence met en roue libre.
- **Écritures** : seules `tick` (et `shutdown`/`Drop`) écrivent sur les actionneurs ;
  `handle_command` ne modifie que l'état et les consignes. **Exception unique** (ADR 0013, qui
  amende l'ADR 0011) : `Resume` reçu en `Halted(Fault)` exécute le `brake()` de test exigé au
  § 8 et est refusé immédiatement (`HaltCauseActive`) si ce frein échoue. C'est une écriture de
  freinage, donc dans le sens sûr ; elle ne concerne pas `Halted(LoopStalled)`, dont l'ordre
  « drapeau abaissé, puis écriture » (ADR 0011) reste garanti.
- **Batterie et reprise** : quelle que soit la raison d'arrêt, `Resume` est refusé tant que la
  tension filtrée est sous le seuil critique plus l'hystérésis ou qu'un épisode critique est en
  cours (la machine d'états ne conserve que la première raison d'arrêt). Ce contrôle précède le
  frein de test, qui n'est alors pas écrit. Ce contrôle est volontairement strict : sans délai de
  grâce, il refuse la reprise dès qu'un épisode critique a commencé, et aussi entre le seuil
  critique et ce seuil plus l'hystérésis. Mieux vaut un rover qui refuse de repartir qu'un rover
  qui repart sur une batterie au bord de la coupure.
- **Gouverneur et courbure** : quand une roue dépasse `max_speed`, les quatre roues sont
  réduites du même facteur (comme `mix_arcade`) pour conserver le rapport entre les côtés, donc
  la courbure demandée par le mode. La rampe d'accélération, elle, s'applique roue par roue : la
  courbure peut donc s'écarter brièvement de la consigne pendant une accélération (au plus
  `full_scale_ramp`), ce qui est accepté.
- **Âge des mesures d'évitement** : une mesure de plus de deux balayages (au moins 1 s) est
  considérée inconnue et le rover s'arrête jusqu'à la mesure suivante.
- **Ordre d'un cycle** : batterie (lue toutes les `battery.period`) → échéances (lien, puis
  commande en `Manual`) → selon l'état : `Active` = capteurs requis, mode, gouverneur,
  `set_wheels`, tête ; `Idle`/`Halted` (hors `LoopStalled`) = frein en attente, tête opérateur
  (en `Idle` seulement) ; `Halted(LoopStalled)` = aucune écriture → télémétrie limitée en
  fréquence (`control.telemetry_period`).
- **Pannes de la tête** : une écriture servo en échec est une erreur d'actionneur comme une
  autre (`Halted(Fault)`).

### 7.2 Pilotage manuel à distance

```mermaid
sequenceDiagram
    autonumber
    participant CL as Client Freenove
    participant RS as FreenoveRemoteServer
    participant CH as canal Request (borné)
    participant RT as runtime
    participant RV as Rover

    CL->>RS: ligne CMD_MOTOR avec 4 duty à 2000
    RS->>RS: parse → Command::Drive(Wheels(0.49 ×4))
    RS->>CH: try_send(Request anonyme : Command, id None)
    RT->>CH: try_recv() (vidage à chaque cycle)
    RT->>RV: handle_request(Drive)
    Note over RV: Idle → Active(Manual), commande horodatée
    RT->>RV: tick() → set_wheels
    Note over CL,RS: le client se tait ou se déconnecte
    RS->>CH: Command::LinkLost (fin de connexion, erreur d'E/S, keepalive TCP / TCP_USER_TIMEOUT ≈ 5 s ou silence > remote.idle_timeout), sauf si une session TRP a la main (ADR 0015 § 7)
    RT->>RV: handle_request(LinkLost)
    RV->>RV: Active → Idle, brake()
```

### 7.3 Session de commande TRP : remplacement et fin (ADR 0015 § 5, § 7)

```mermaid
sequenceDiagram
    participant B1 as Navigateur 1
    participant B2 as Navigateur 2
    participant T as remote-trp-ctl
    participant A as RemoteArbiter
    participant Q as file de commandes
    T->>A: enter_trp (bail n° 1)
    T->>Q: Stop (réessayé ≤ 1 s)
    T-->>B1: Welcome
    B2->>T: Hello { takeover } (remis par remote-web)
    T->>Q: LinkLost (SessionGuard, avant tout écrit)
    T-->>B1: Goodbye(Replaced)
    Note over T,A: bail n° 1 rendu : sans effet, rien n'a rouvert Freenove
    T->>A: enter_trp (bail n° 2)
    T->>Q: Stop
    T-->>B2: Welcome
    Note over B2,T: silence > 1 s, Goodbye, erreur ou arrêt
    T->>Q: LinkLost (SessionGuard)
    T-->>B2: Goodbye(raison)
    T->>A: bail n° 2 rendu → Resuming (remote.resume_delay)
```

## 8. Machine d'états du rover

```mermaid
stateDiagram-v2
    [*] --> Booting
    Booting --> Idle : actionneurs en position sûre
    Booting --> [*] : échec d'initialisation, erreur Init

    Idle --> Active : SetMode(kind) ou Drive (→ Manual)
    Active --> Active : SetMode(autre kind)
    Active --> Idle : Stop, LinkLost, CommandTimeout, LinkTimeout

    Idle --> Halted : EmergencyStop, Fault, BatteryCritical, LoopStalled
    Active --> Halted : EmergencyStop, Fault, BatteryCritical, LoopStalled
    Halted --> Idle : Resume (cause disparue)
    Halted --> Halted : WatchdogTripped (raison → LoopStalled)

    Idle --> ShuttingDown : Shutdown
    Active --> ShuttingDown : Shutdown
    Halted --> ShuttingDown : Shutdown
    ShuttingDown --> [*] : moteurs freinés, tête relâchée, LED éteintes

    note right of Active
        SetMode(kind) entre directement dans le mode demandé.
        Drive ramène toujours en Manual.
    end note

    state Active {
        Manual --> ObstacleAvoidance : SetMode
        Manual --> LineFollowing : SetMode
        Manual --> LightFollowing : SetMode
        ObstacleAvoidance --> Manual : SetMode ou Drive
        LineFollowing --> Manual : SetMode ou Drive
        LightFollowing --> Manual : SetMode ou Drive
    }
```

```rust
/// Why the rover refuses to move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HaltReason {
    /// Operator-requested emergency stop.
    EmergencyStop,
    /// An actuator failed or a sensor failed repeatedly.
    Fault,
    /// Filtered battery voltage under the critical threshold.
    BatteryCritical,
    /// The loop watchdog fired and cut the actuators.
    LoopStalled,
}

/// Rover lifecycle (State pattern, enum flavour).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RoverState {
    /// Actuators being put in a safe position.
    Booting,
    /// Safe and stationary, waiting for orders.
    Idle,
    /// Driving with the given mode.
    Active(ModeKind),
    /// Stopped until `Resume` and the cause has cleared.
    Halted(HaltReason),
    /// Final safe-state sequence in progress.
    ShuttingDown,
}
```

Règles complémentaires :

- `Resume` depuis `Halted(BatteryCritical)` n'est accepté que si la tension filtrée dépasse le
  seuil critique **plus une hystérésis** ; depuis `Halted(Fault)`, seulement si un `brake()` de
  test réussit.
- Une `Drive` dans un mode autonome repasse en `Manual` : l'opérateur reprend toujours la main.
- `WatchdogTripped` mène à `Halted(LoopStalled)` **sans écriture d'actionneur** (la coupure est
  déjà faite et le `TripFlag` refuserait l'écriture). `Resume` depuis `Halted(LoopStalled)` est
  accepté ; le runtime abaisse alors le `TripFlag` avant le `tick` suivant (§ 9.1).
- `WatchdogTripped` **prime sur toute autre raison d'arrêt** : reçue en `Halted(Fault)`,
  `Halted(EmergencyStop)` ou `Halted(BatteryCritical)`, elle remplace la raison par
  `LoopStalled` ; elle est ignorée en `ShuttingDown`. Sinon, un cycle engagé au moment de la
  coupure (écriture refusée par le `TripFlag` → `Halted(Fault)`) laisserait le rover bloqué :
  le `brake()` de test exigé par `Resume` depuis `Fault` serait refusé tant que le drapeau est
  levé, et le drapeau n'est abaissé que par un `Resume` depuis `LoopStalled`. Une panne réelle
  réapparaît au cycle suivant le `Resume` et ramène en `Halted(Fault)`.
- En `Halted`, une **nouvelle raison d'arrêt ne remplace pas** la raison courante (la première
  cause doit être levée par `Resume`), sauf `WatchdogTripped` qui prime (règle ci-dessus).
- `PointHead` est refusée (`NotAllowedInState`) hors `Idle` et `Active` ; `SetBuzzer`/`SetLeds`
  sont refusées en `ShuttingDown`.
- La fonction pure reçoit des déclencheurs (`Trigger` : `Initialized`, `ModeRequested`,
  `DriveRequested`, `StopRequested`, `LinkLost`, `CommandTimeout`, `Halt(raison)`,
  `WatchdogTripped`, `Resume { cause_cleared }`, `Shutdown`) et rend une `Transition`
  (`To(état)`, `Stay`, `Rejected(CommandRejected)`). La façade traduit chaque `Command` et chaque
  règle de sûreté en déclencheur et évalue elle-même `cause_cleared`.
- `Booting` n'existe que pendant `Rover::new` : un échec y est rendu comme `RoverError::Init`
  (le binaire appelle alors `cut_all()` et s'arrête) au lieu d'un état `Halted`.
- La fonction de transition `RoverState::on(self, Trigger) -> Transition` est pure et testée de
  manière exhaustive (toutes paires état × déclencheur).

## 9. Arrêt sûr

Défense en profondeur, de la plus fine à la plus grossière (ADR 0007) :

| Couche | Déclencheur | Action | Où |
|---|---|---|---|
| 1. Timeout de commande | `Active(Manual)` sans `Drive` depuis `command_timeout` (5 s par défaut, décision de l'utilisateur, ADR 0014) | `brake()`, → `Idle` | `core::safety::Deadline` |
| 2. Perte de lien | `LinkLost` (déconnexion, erreur d'E/S, keepalive TCP et `TCP_USER_TIMEOUT` ≈ 5 s, silence > `remote.idle_timeout` 75 s ; réessayée si la file est pleine, ADR 0014) ou rien reçu depuis `rover.safety.link_timeout` (2 s, si `require_heartbeat`) | `brake()`, → `Idle` | remote + `core::safety` |
| 2 bis. Lien TRP (client navigateur, ADR 0015 § 5) | Homme mort : conduite non nulle non répétée depuis `trp.drive_refresh` (300 ms) ; délai de lien : aucune trame valide depuis `trp.link_timeout` (1 s) ; trame altérée ou rejouée ; fin de session, panique comprise | `Stop` réessayé (homme mort) ; `LinkLost` mis en file par `SessionGuard` (RAII) avant le `Goodbye` ; `brake()`, → `Idle` | `remote::trp` (`protocole-trp.md` § 8) |
| 3. Batterie critique | tension filtrée (médiane glissante) < seuil pendant `battery_grace` | `brake()`, → `Halted(BatteryCritical)` | `core::safety` |
| 4. Watchdog de boucle | battement absent depuis `loop_watchdog_timeout` (250 ms = 5 cycles) | `TripFlag` levé, `EmergencyStop::cut_all()` via un descripteur I²C dédié, répété tant que le drapeau est levé ; `Command::WatchdogTripped` → `Halted(LoopStalled)` | thread superviseur (bin) + `core::safety` + adaptateurs PCA9685 (ADR 0011) |
| 5. RAII | `Drop` de `Rover` puis de `PcaDrivetrain` (fin normale, panique avec déroulement) | `brake()` puis coupure des canaux moteurs | core + hardware |
| 6. Signaux | SIGINT / SIGTERM | `Command::Shutdown` → séquence d'arrêt, `join` | bin |
| 7. systemd | arrêt du service, plantage, SIGKILL, OOM | `ExecStopPost=terrarover stop` ; `ExecStartPre=terrarover stop` au démarrage ; configuration invalide → coupure avec le bus et l'adresse par défaut, puis sortie en erreur | `deploy/terrarover.service` |

**Risque résiduel** : le PCA9685 conserve ses sorties si le Pi plante (noyau figé, coupure du
Pi seul) ; le watchdog matériel du SoC redémarre le Pi mais ne réinitialise pas le PCA9685, d'où
`ExecStartPre`. Une coupure réellement indépendante exigerait la broche `OE` du PCA9685 reliée à
un GPIO (**à vérifier**, `materiel.md` § 10). Un thread de session TRP bloqué sans panique ne
borne plus par le lien un mode autonome lancé depuis le navigateur ; seul `command_timeout`
borne la conduite manuelle (ADR 0015, Conséquences).

`panic = "unwind"` est **obligatoire** dans le profil `release` : avec `abort`, aucun `Drop` ne
s'exécute.

### 9.1 Watchdog de boucle

Décision : ADR 0011. Les types partagés vivent dans `core::safety` mais **ne font pas partie de
`RoverPorts`** : le `Rover` apprend le déclenchement uniquement par `Command::WatchdogTripped`.

```mermaid
sequenceDiagram
    autonumber
    participant CT as thread contrôle
    participant HB as Heartbeat
    participant SV as thread superviseur
    participant TF as TripFlag
    participant AD as PcaDrivetrain / PcaServo
    participant ES as PcaEmergencyStop (fd I²C dédié)
    participant CH as canal Request

    loop toutes les 50 ms
        CT->>HB: beat(now)
    end
    Note over CT: blocage (bogue, boucle infinie, verrou du bus tenu en espace utilisateur)
    SV->>HB: last()
    SV->>SV: LoopWatchdog.is_stalled(now, last)
    SV->>TF: raise()
    SV->>ES: cut_all() (ALL_LED_OFF_H = 0x10)
    SV->>CH: try_send(WatchdogTripped), réessayé si canal plein (abandon si déconnecté)
    loop tant que le drapeau est levé, toutes les 50 ms
        SV->>ES: cut_all()
    end
    Note over AD: avant chaque écriture : is_raised() ? alors refus (PortError Unavailable)
    CT->>CH: la boucle reprend, vide le canal
    CT->>CT: handle_request(WatchdogTripped) → Halted(LoopStalled), aucune écriture
    Note over CT: plus tard : Resume accepté → le runtime appelle TripFlag.clear()
    SV->>TF: is_raised() faux → fin des coupures répétées
```

Les deux parades sont cumulées parce qu'aucune ne suffit seule :

- **Relecture du drapeau par l'adaptateur** : `PcaDrivetrain` et `PcaServo` lisent le
  `TripFlag` juste avant chaque transaction I²C ; une fois le drapeau levé, toute nouvelle
  écriture est refusée. Reste une fenêtre « drapeau lu, puis coupure, puis écriture ».
- **Coupure répétée par le superviseur** : cette fenêtre est refermée au plus une période
  superviseur plus tard (50 ms), car `cut_all()` est réécrit tant que le drapeau est levé (une
  écriture normale `LEDn_OFF_H` < `0x10` efface le bit de coupure du canal concerné).
- **Cache des canaux** : `PcaDrivetrain` n'écrit que les canaux modifiés. Une coupure faite par
  un autre écrivain (superviseur, `terrarover stop`) rend ce cache faux : une consigne identique
  à la précédente ne serait pas réécrite et la roue resterait coupée alors que la télémétrie la
  dit freinée ou alimentée. L'adaptateur invalide donc son cache quand le compteur de
  déclenchements du `TripFlag` a changé depuis sa dernière écriture, et après toute écriture en
  échec (état réel du registre inconnu).

```rust
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Duration;
use crate::units::Timestamp;

/// Flag raised by the loop watchdog when it cuts the actuators.
///
/// Shared (`Arc`) by the supervisor (raises it), the PCA9685 adapters (check it
/// before every write) and the runtime (clears it once `Resume` is accepted).
/// It is deliberately not part of `RoverPorts`.
#[derive(Debug, Default)]
pub struct TripFlag {
    raised: AtomicBool,
    /// Incremented on every `raise`; lets adapters detect an external cut-off
    /// and invalidate their register cache.
    trips: AtomicU64,
}

impl TripFlag {
    /// Raises the flag and increments the trip counter (`SeqCst`: must be
    /// visible before the cut-off write).
    pub fn raise(&self);
    /// Lowers the flag.
    pub fn clear(&self);
    /// Returns `true` while the flag is raised.
    pub fn is_raised(&self) -> bool;
    /// Number of times the flag has been raised since creation.
    pub fn trip_count(&self) -> u64;
}

/// Time of the last completed control cycle, written by the control thread.
///
/// Stored as nanoseconds since the clock origin (`u64` covers ~584 years).
/// The supervisor starts checking only after the first beat, so that a slow
/// start-up (`Rover::new`, hardware initialisation) does not trip it.
#[derive(Debug, Default)]
pub struct Heartbeat(AtomicU64);

impl Heartbeat {
    /// Records a beat at `now`.
    pub fn beat(&self, now: Timestamp);
    /// Returns the time of the last beat, or `None` before the first one
    /// (stored as nanoseconds + 1, `0` meaning "never beaten").
    pub fn last(&self) -> Option<Timestamp>;
}

/// Pure stall detection, testable with constructed timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopWatchdog {
    timeout: Duration,
}

impl LoopWatchdog {
    /// Creates a watchdog that fires when no beat happened for `timeout`.
    pub const fn new(timeout: Duration) -> Self;
    /// Returns `true` if `now - last_beat` exceeds the timeout.
    pub fn is_stalled(&self, now: Timestamp, last_beat: Timestamp) -> bool;
    /// `is_stalled` on a `Heartbeat`; never stalled before the first beat.
    pub fn check(&self, now: Timestamp, heartbeat: &Heartbeat) -> bool;
}
```

Écart d'implémentation : `Heartbeat::last` rend `Option<Timestamp>` (et non `Timestamp`) pour
rendre explicite la règle « pas de vérification avant le premier battement » ; `LoopWatchdog::check`
l'applique.

Limite : le descripteur dédié contourne les verrous **en espace utilisateur** (`Mutex` du bus
partagé), pas le verrou de l'adaptateur I²C du noyau. Si le bus lui-même est figé (SDA tenue
basse, transfert noyau bloqué), `cut_all()` échoue ou attend aussi : seule une coupure matérielle
(broche `OE`, § 9) couvre ce cas.

### 9.2 Arrêt du processus

```mermaid
sequenceDiagram
    autonumber
    participant OS as systemd / terminal
    participant MN as thread principal
    participant CT as thread contrôle
    participant RV as Rover
    participant DT as PcaDrivetrain

    OS->>MN: SIGTERM
    MN->>CT: Command::Shutdown
    CT->>RV: handle_request(Shutdown) puis tick()
    RV->>DT: brake()
    RV->>RV: tête au centre puis release(), StateChanged vers ShuttingDown (IndicatorObserver éteint LED et buzzer)
    RV-->>CT: RoverStatus { finished: true }
    CT->>CT: drop(Rover) → drop(PcaDrivetrain) → canaux moteurs à 0
    CT-->>MN: join()
    MN->>MN: arrêt caméra (drop : SIGTERM, délai, puis kill + wait), fermeture réseau
    MN-->>OS: code de sortie
    OS->>OS: ExecStopPost = terrarover stop
```

En cas de panique du thread de contrôle, le déroulement exécute les mêmes `Drop` ; le thread
principal détecte l'erreur au `join`, déclenche `cut_all()` par sécurité et sort en erreur.
Aucun `Drop` de la chaîne ne doit paniquer (erreurs ignorées et journalisées) : une panique
pendant le déroulement provoque un `abort` et interrompt les `Drop` suivants.

### 9.3 Points tranchés (anciennement ouverts)

Décisions de l'utilisateur, 2026-12-07 :

| # | Question | Décision | Trace |
|---|---|---|---|
| 1 | Course entre la coupure et un cycle en cours | Les deux parades : l'adaptateur moteur (et servo) relit le `TripFlag` avant chaque écriture **et** le superviseur répète `cut_all()` tant que le drapeau est levé | § 9.1, ADR 0011 |
| 2 | Comment le `Rover` apprend le déclenchement | `Command::WatchdogTripped` envoyée par le superviseur sur le canal de commandes existant ; pas de `Heartbeat` ni de drapeau dans `RoverPorts` | § 5.7, § 8, ADR 0011 |
| 3 | Propriété du buzzer et des LED | Seul `IndicatorObserver` possède `Buzzer` et `LedStrip` ; retirés de `RoverPorts` ; `SetBuzzer`/`SetLeds` passent par `RoverEvent::IndicatorRequested` | § 5.1, § 5.7, § 5.9, ADR 0012 |
| 4 | Arrêt de la caméra | Arrêt propre : SIGTERM, délai court, puis `kill` + `wait` ; dépendance `rustix` (pas d'`unsafe`) | § 11, ADR 0005 |
| 5 | Valeur par défaut de `rover.safety.command_timeout` | 5 s (au lieu de 500 ms) : le client Freenove n'envoie qu'un ordre par appui de touche ; risque résiduel recalculé | § 9, § 12, ADR 0014 |
| 6 | Ordres mecanum du client Freenove | `CMD_M_MOTOR` converti en conduite classique (moyenne par côté) ; `CMD_CAR_ROTATE` en rotation continue → `Stop` | § 3.2, [protocole-freenove.md](protocole-freenove.md) § 2.2 |

## 10. Concurrence, temps et mémoire

Modèle synchrone à threads (ADR 0003) :

| Thread | Rôle | Cadence | Communication |
|---|---|---|---|
| `main` | Construction, signaux (`SignalHandler`, scruté toutes les 100 ms), arrêt ordonné, `join` | événementielle | envoie `Shutdown` |
| `control` | Possède `Rover` ; vide le canal, `tick()`, battement | 50 ms, échéances absolues (pas de dérive) | `Receiver<Request>` ; observateurs |
| `supervisor` | `LoopWatchdog` sur le battement ; coupure répétée tant que le drapeau est levé | 50 ms | `Arc<Heartbeat>`, `Arc<TripFlag>`, `Arc<dyn EmergencyStop>`, `SyncSender<Request>` (`WatchdogTripped`) |
| `remote-cmd` | Serveur TCP commandes (1 client), lecture avec timeout, keepalive TCP ; réessais de `LinkLost`/`Stop` | E/S bloquantes | `SyncSender<Request>` ; `Receiver<RoverEvent>` ; `Arc<RemoteArbiter>` (suspendu pendant une session TRP) |
| `remote-video` | Envoi de la dernière image | ≤ fps caméra | `Arc<SharedCamera>` (caméra partagée avec la vidéo TRP) ; `Arc<RemoteArbiter>` |
| `remote-web` (ADR 0015, `[trp] enabled`) | TLS, page de pilotage, WebSocket, poignée de main Noise et `Hello` ; une connexion à la fois, ≤ `handshake_timeout` (2 s) | E/S bloquantes | `SessionQueue` (×2, contrôle et vidéo) |
| `remote-trp-ctl` (ADR 0015, `[trp] enabled`) | Session de commande TRP : ordres, acquittements, heartbeat, homme mort, événements | Lecture ≤ 20 ms | `SessionInbox` ; `SyncSender<Request>` ; `Receiver<RoverEvent>` (son propre `ChannelObserver`) ; `Arc<RemoteArbiter>` ; `Arc<RequestIds>` |
| `remote-trp-video` (ADR 0015, `[trp] enabled`) | Session vidéo TRP : dernière image découpée | ≤ `max_frame_rate` (15 i/s) | `SessionInbox` ; `Arc<SharedCamera>` |
| `camera-reader` | Lecture de `rpicam-vid` (stdout), découpage JPEG | fps caméra | emplacement unique « dernière image » |
| processus `rpicam-vid` | Capture et encodage MJPEG | 15 fps | tube stdout |
| `sim-clock` (`run --sim` seulement) | Fait suivre le temps réel à la `ManualClock` du monde simulé | 2 ms | `Arc<ManualClock>` |

- Canaux **bornés** (`std::sync::mpsc::sync_channel`) ; les producteurs utilisent `try_send` :
  le thread de contrôle n'est jamais bloqué par le réseau, et inversement.
- Budget d'un cycle de 50 ms (estimations à mesurer) : ultrason ≤ 20 ms, écriture des 8 canaux
  moteurs en une transaction auto-incrémentée ≈ 3 ms à 100 kHz (< 1 ms à 400 kHz), servos ≈ 1 ms,
  ADC ≈ 0,5 ms par voie. L'adaptateur moteur n'écrit que les canaux modifiés.
- Mémoire : cible < 32 Mo de RSS pour `terrarover` (à mesurer), images de ≈ 15–30 Ko partagées
  par `Arc<[u8]>`, au plus 2 images vivantes. Pas d'allocation dans le chemin chaud du cycle
  hors événements.
- Option ultérieure : priorité temps réel (`SCHED_FIFO`) pour `control`, nécessite
  `CAP_SYS_NICE` ; non retenue au départ.

## 11. Caméra sur Zero 2 W

Choix (ADR 0005) : processus enfant `rpicam-vid` en MJPEG 400 × 300 à 15 fps vers stdout,
découpé par marqueurs JPEG `FFD8`/`FFD9` dans `RpicamCamera`.

- **Isolation** : un plantage de la pile caméra ne touche pas la boucle de contrôle.
- **Coût CPU** : encodage MJPEG par le VideoCore (encodeur matériel des Pi ≤ 4, **à confirmer**
  sur Zero 2 W) ; aucun décodage côté Rust pour le streaming.
- **Mémoire bornée** : une seule image conservée, les anciennes sont abandonnées.
- **RAII** : `Drop` de `RpicamCamera` arrête proprement le processus enfant : SIGTERM (`rustix::process::kill_process`, sans `unsafe`) pour que `rpicam-vid` libère la caméra, attente bornée (`stop_grace`, 500 ms par défaut, par `try_wait`), puis `kill` + `wait` (ADR 0005).
- **Vision future** (suivi de ligne par caméra, détection) : demander `PixelFormat::Yuv420` à
  faible résolution (160 × 120) et utiliser directement le plan Y (niveaux de gris) sans décodage,
  dans un thread dédié limité à un cœur. Le streaming simultané imposerait alors un encodage JPEG
  logiciel à fréquence réduite, ou une réévaluation de l'ADR 0005 (`libcamera-rs`). Pas d'OpenCV
  (empreinte et compilation croisée).

## 12. Configuration

Un fichier TOML unique, lu par le binaire (`terrarover::config::Config`) puis découpé en
`RoverConfig` (cœur, comportement, section `[rover]`) et `HardwareConfig` (matériel, section
`[hardware]`), plus les sections propres au binaire `[remote]`, `[trp]` (client navigateur, ADR 0015 § 10), `[runtime]` et `[log]`. Les
valeurs matérielles viennent de `materiel.md`. Les clés sont les noms des champs `serde`, sans
couche de traduction. Les durées sont des chaînes « entier + unité » (`ns`, `us`, `ms`, `s`),
par exemple `"500ms"`, `"2s"`, `"10us"` (`core::config::parse_duration`, appliqué par
`#[serde(with = "core::config::duration_format")]`) : un nombre sans unité ou décimal est
refusé, pour qu'une faute de frappe ne multiplie pas un délai de sûreté par 1000. Chaque clé est
facultative, sauf `hardware.board.pcb_version` quand le matériel réel est utilisé ; une clé
inconnue est refusée **dans toutes les sections** (`deny_unknown_fields` sur les structures de
configuration du binaire, du cœur et du matériel) : un réglage de sûreté mal orthographié
arrête le démarrage au lieu de garder silencieusement sa valeur par défaut.

Fichier de référence commenté, avec **toutes** les valeurs par défaut :
[`config/terrarover.example.toml`](../config/terrarover.example.toml) (un test vérifie qu'il se
charge et qu'il est égal aux valeurs par défaut). Simulation sur PC :
[`config/sim.toml`](../config/sim.toml). Extrait :

```toml
[rover.control]
period = "50ms"                                      # cycle de contrôle (20 Hz)

[rover.safety]
command_timeout = "5s"                               # Manual : arrêt sans Drive frais
require_heartbeat = false                            # le client Freenove n'a pas de heartbeat
max_speed = 0.8

[hardware.board]
pcb_version = "V1"               # OBLIGATOIRE : "V1" ou "V2"

[hardware.motors]                # canaux PCA9685 (avant, arrière)
front_left = { forward = 1, backward = 0 }

[remote]
command_address = "0.0.0.0:5000"
video_address = "0.0.0.0:8000"
idle_timeout = "75s"                                 # "0s" = désactivé
keepalive_idle = "2s"                                # keepalive TCP (Linux) ; "0s" = désactivé

[trp]                            # client navigateur (ADR 0015), désactivé par défaut
enabled = false
psk_file = "/etc/terrarover/trp.key"                 # ni groupe ni autres (600), sinon refus
link_timeout = "1s"

[trp.web]
address = "0.0.0.0:8443"
cert_file = "/etc/terrarover/tls/cert.pem"
key_file = "/etc/terrarover/tls/key.pem"             # mode 600

[runtime]
loop_watchdog_timeout = "250ms"

[log]
level = "info"                   # RUST_LOG est prioritaire
```

Correspondance avec `RoverConfig` (`core::config`, `Default` = valeurs du fichier de
référence, `serde` derrière la feature du même nom) : sous-structures `control` (`period`,
`telemetry_period`, 500 ms), `safety` (`command_timeout`, `link_timeout`, `require_heartbeat`,
`max_speed`, `full_scale_ramp`, `max_consecutive_sensor_errors` = 3), `battery` (`period`,
`warning`, `critical`, `hysteresis`, `critical_grace` = 3 s), `head` (`HeadLimits`, limites
logicielles −80°/+80° et −20°/+70°) et `modes` (`obstacle`, `line`, `light`). La rampe est
exprimée par une durée, `full_scale_ramp` (temps de 0 à pleine puissance, 500 ms), et non par
une accélération nue, pour respecter la règle « aucune primitive nue ». `RoverConfig::validate`
vérifie la cohérence (période non nulle, `critical < warning`, limites de tête contenant le
centre, distances d'évitement ordonnées).

Correspondance avec `HardwareConfig` (`hardware::config`, `serde` derrière la feature du même
nom ; valeurs Freenove par défaut, seul `board.pcb_version` est obligatoire) : sections `board`
(`pcb_version`, `connect_version`, `i2c_bus`, `gpio_chip`, `spi_device`), `pwm` (`address`,
`frequency`), `motors` (`front_left` … `rear_right`, chacun `{ forward, backward }`),
`servos.pan` / `servos.tilt` (`channel`, `center_pulse`, `inverted`, `min_angle`, `max_angle`,
`min_pulse`, `max_pulse`, `microseconds_per_degree` ; section complète ou absente), `analog`
(`address`, `left_light`, `right_light`, `battery`, `max_read_attempts`), `ultrasonic`
(`trigger_line`, `echo_line`, `timing` : `max_range`, `min_interval`, `trigger_pulse`,
`echo_start_timeout`, `speed_of_sound_mm_per_s`), `line` (`lines`, `active_low`, `samples`),
`buzzer` (`enabled`, `line`, `active_high`), `leds` (`enabled`, `count`, `order`,
`spi_speed_hz`) et `camera` (`enabled`, `program`, `width`, `height`, `frames_per_second`,
`horizontal_flip`, `vertical_flip`, `stop_grace`, `restart_backoff_initial`,
`restart_backoff_max`, `max_frame_bytes`).

Sections du binaire (`terrarover::config`) : `remote` (`enabled`, `command_address`,
`video_enabled`, `video_address`, `idle_timeout`, `keepalive_idle` (2 s, `"0s"` désactive), `keepalive_interval` (1 s),
`keepalive_count` (3, validés aux limites du noyau), `write_timeout`, `max_line_bytes`, `max_frame_rate`,
`resume_delay` (30 s, fermeture de Freenove après une session TRP, ADR 0015 § 7)), `trp` (`enabled` = faux, `psk_file`, `ping_period` 200 ms, `link_timeout` 1 s, `drive_refresh` 300 ms — tous ≤ 65 535 ms car annoncés au navigateur en millisecondes, `ping_period` ≤ moitié de `link_timeout` —, `handshake_timeout` 2 s, `max_frame_rate` 15, et `web` : `address` port 8443, `cert_file`, `key_file`, `max_request_bytes` 8 Kio ; ADR 0015 § 10), `runtime` (`loop_watchdog_timeout`, 250 ms, supérieur à
`rover.control.period` ; `supervisor_period`, 50 ms ; `shutdown_timeout`, 2 s ;
`command_queue`, `event_queue`, 64) et `log` (`level`, filtre `tracing-subscriber`).

Différence Pi 3 / Zero 2 W : aucune dans le code ; seules la résolution/fps caméra et
éventuellement `rover.control.period` peuvent être ajustées par fichier (`config/zero2w.toml`).

Remarque sur le client Freenove : il n'émet qu'un ordre à l'appui d'une touche et un arrêt au
relâchement (**vérifié** dans `Client/Main.py`, [protocole-freenove.md](protocole-freenove.md)
§ 6). D'où la valeur par défaut de `rover.safety.command_timeout` : **5 s** (décision de
l'utilisateur, 2026-12-07) ; une touche maintenue roule au plus 5 s, le relâchement et la perte
de lien arrêtent le rover. Risque résiduel chiffré : ADR 0014. Le client navigateur (TRP)
répète ses ordres à 10 Hz ; ses délais (homme mort 0,3 s, lien 1 s) sont portés par
l'adaptateur, et `command_timeout` reste à 5 s pour Freenove (ADR 0015 § 5).

## 13. Stratégie de test

| Niveau | Où | Outils |
|---|---|---|
| Unitaire, cœur | `#[cfg(test)]` dans chaque module de `terrarover-core` | faux locaux, `Timestamp` construits |
| Transitions d'états | `core::state` | table exhaustive état × déclencheur |
| Scénarios | `crates/terrarover-core/tests/` | `terrarover-sim` : `ManualClock`, `SimWorld`, `FaultInjector` (ex. « obstacle à 25 cm → contournement », « bus I²C en panne → Halted(Fault) + cut_all », « WatchdogTripped → Halted(LoopStalled) sans écriture, puis Resume → TripFlag abaissé ») |
| Pilotes de puces et adaptateurs | `terrarover-hardware` `#[cfg(test)]`, `tests/safety_chain.rs` | `embedded-hal-mock` (transactions I²C/SPI/GPIO attendues octet par octet), faux `EchoPins` et horloge locale ; processus `rpicam-vid` simulé par des scripts `sh` (arrêt SIGTERM, SIGKILL après délai, redémarrage) |
| Protocole | `terrarover-remote` `#[cfg(test)]` (`freenove::protocol`) | analyse/encodage de lignes `CMD_*` sans réseau : cas limites, hors plage, champs manquants, CRLF, plusieurs lignes par paquet, ligne coupée entre deux lectures, ligne sans fin |
| Serveurs réseau | `crates/terrarover-remote/tests/` | TCP réel sur `127.0.0.1`, port 0 : commandes reçues, `LinkLost` à la déconnexion et après silence, télémétrie renvoyée, client unique, trames vidéo préfixées, pas de doublon, cadence, arrêt rapide ; caméra `SimCamera` |
| Runtime | `crates/terrarover/tests/runtime_sim.rs`, `runtime` `#[cfg(test)]` | Runtime complet en simulation : commande TCP → moteurs simulés, perte de lien → `Idle`, télémétrie et vidéo, `Shutdown` → threads joints et sorties coupées, boucle bloquée → watchdog (`TripFlag`, `cut_all`, `Halted(LoopStalled)`) puis `Resume` → drapeau abaissé, échec d'initialisation → `cut_all` ; `Supervisor` avec horloge manuelle |
| Exécutable | `crates/terrarover/tests/cli.rs` | `terrarover` lancé en processus (construit avec `--features sim`) : aide et version, bannière hors terminal (une ligne pour `--help`, un message de journal pour `run`, rien pour `stop`), erreurs de ligne de commande et de configuration, `stop` avec configuration invalide (coupure de repli puis erreur), `run --sim` arrêté proprement par SIGTERM |
| Client navigateur | `terrarover-pilot-web` `#[cfg(test)]` | Sessions contre un faux rover (`ServerSession` de `terrarover-trp`), horloge `Millis` fournie par le test : poignée de main, mauvaise clé, `Busy`, heartbeat et perte de lien, répétition et limitation de la conduite, « commandes au repos d'abord », conduite périmée après un gel de la page, étiquetage des acquittements, réassemblage vidéo, politique de reconnexion (`ReconnectPolicy`) ; page essayée dans Chrome sans interface contre `run --sim` (ADR 0015, note 49) |
| Client navigateur ↔ rover | `crates/terrarover/tests/runtime_trp.rs` : client TRP brut (étape 6) ; `pilot_client.rs` : logique de la page (étape 8) ; feature `sim` | Logique de session de la page (`ControlPilot`, `VideoPilot`, `ReconnectPolicy`) exécutée **nativement** sur TLS + WebSocket réels contre le runtime complet en simulation ; une boucle de test (`tests/common/native.rs`) joue le rôle de `app.js`. Vérifié sur les moteurs simulés : conduite tenue puis relâchée, double acquittement de chaque ordre, arrêt d'urgence et reprise avec commande tenue, page figée arrêtée par l'homme mort avant la fin du lien, reprise de sa propre session fantôme (`takeover`), second appareil `Busy` puis « Prendre la main », vidéo maintenue par ses `Ping` puis caméra éteinte, mauvaise clé sans effet sur Freenove, `Goodbye(Shutdown)` à l'arrêt (ADR 0015, notes 50 à 52) |
| Sur cible | manuel, roues levées | `terrarover run --config ...`, `terrarover stop` |

## 14. Évolutions prévues

- Protocole TRP : fait (ADR 0015, `protocole-trp.md`). Restent à mesurer sur le Zero 2 W la
  charge CPU (TLS + Noise + vidéo) et à essayer la page sur téléphone. Écartée pour la version 1,
  à rouvrir si besoin : clé par appareil (motifs Noise `IK`/`KK`). Évolution possible : saisie
  de la clé par QR code.
- Mode de vision (`DriveMode` recevant des caractéristiques d'image calculées hors du cycle).
- Navigation (planification) au-dessus des modes : nouveau module du cœur, mêmes ports.
