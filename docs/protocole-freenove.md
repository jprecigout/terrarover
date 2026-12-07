# Protocole TCP du client Freenove

Ce document décrit le protocole parlé par le client de pilotage livré avec le kit Freenove
4WD Smart Car et sa prise en charge par `terrarover-remote` (ADR 0009). Il a été relevé dans le
code de référence Freenove (serveur Python `Code/Server/` : `main.py`, `message.py`,
`command.py`, `tcp_server.py`, `server.py`, `motor.py`, `servo.py`, `led.py` ; client PC
`Code/Client/` : `Main.py`, `Command.py`, `Video.py`). Ce code n'a été que lu, jamais exécuté.

Implémentation : `crates/terrarover-remote/src/freenove/` — `protocol.rs` (analyse et encodage
purs), `command_server.rs` (port 5000), `keepalive.rs` (keepalive TCP du client de commande),
`video_server.rs` (port 8000).

L'API publique d'analyse est `Session::handle_line` (une `Session` par connexion) : elle seule
garde la pose de la tête entre deux `CMD_SERVO`, qui ne déplacent qu'un servo chacun. Il n'existe
volontairement pas de fonction d'analyse sans état rendant une `Command`, qui recentrerait
l'autre axe à chaque message. `parse_message` (sens d'une ligne, sans état) reste disponible.

## 1. Vue d'ensemble

| Canal | Port | Sens | Format |
|---|---|---|---|
| Commandes | 5000 | client → rover | lignes texte UTF-8 terminées par `\n`, champs séparés par `#` |
| Télémétrie | 5000 | rover → client | même format, même connexion |
| Vidéo | 8000 | rover → client | images JPEG, chacune précédée de sa longueur (`u32` petit-boutiste) |

```mermaid
sequenceDiagram
    autonumber
    participant CL as Client Freenove
    participant CS as FreenoveRemoteServer (5000)
    participant VS as VideoServer (8000)
    participant RT as thread contrôle

    CL->>CS: connexion TCP
    CL->>VS: connexion TCP
    VS->>VS: Camera::start
    loop images
        VS-->>CL: longueur u32 LE + JPEG
    end
    CL->>CS: CMD_POWER (au démarrage puis toutes les 60 s)
    CL->>CS: CMD_MOTOR#1500#1500#1500#1500 (appui sur W)
    CS->>RT: try_send(Command::Drive(Wheels))
    CL->>CS: CMD_MOTOR#0#0#0#0 (relâchement)
    CS->>RT: try_send(Command::Stop)
    RT-->>CS: RoverEvent::Telemetry (canal borné)
    CS-->>CL: CMD_POWER#7.40
    CL--xCS: déconnexion
    CS->>RT: Command::LinkLost (réessayée jusqu'à acceptation)
    VS->>VS: Camera::stop
```

Règles de découpage, identiques au serveur de référence (`Message_Parse.parse`) :

- les espaces autour de la ligne sont retirés (donc un `\r` final : CRLF accepté) ;
- le premier champ est le nom de la commande, **sensible à la casse** ;
- les champs vides sont ignorés (ex. `#` final) ;
- un nombre peut être décimal : il est arrondi (`round(float(x))` chez Freenove ; arrondi
  « au plus loin de zéro » ici, la différence ne concerne que les valeurs en `.5` exact) ;
- les champs en trop sont ignorés.

Différence volontaire : chez Freenove, un champ non numérique autre que `one`/`two`/`three`/`four`
devient silencieusement `0` ; ici c'est une erreur (`ProtocolError::InvalidNumber`) et la ligne
est ignorée.

## 2. Commandes reçues (client → rover)

Liste complète des `CMD_*` de `Server/command.py` et `Client/Command.py` :

| Commande | Paramètres | Sens Freenove | Traduction TerraRover |
|---|---|---|---|
| `CMD_MOTOR` | `d1#d2#d3#d4`, chacun dans `-4095..=4095` | Rapport cyclique de chaque moteur, ordre `set_motor_model` : avant gauche, arrière gauche, avant droit, arrière droit ; le serveur multiplie par 0,8 | `Command::Drive(DriveCommand::Wheels)` avec `Speed = d / 4095` ; **les quatre à 0 → `Command::Stop`** |
| `CMD_M_MOTOR` | `angle1#vitesse1#angle2#vitesse2` | Translation omnidirectionnelle (roues mecanum) | **Non pris en charge → `Command::Stop`** (sûreté) |
| `CMD_CAR_ROTATE` | `angle1#vitesse1#angle2#vitesse2` | Mode rotation (thread de rotation continue, roues mecanum) | **Non pris en charge → `Command::Stop`** (sûreté) |
| `CMD_SERVO` | `servo#angle`, servo `0..=7`, angle `0..=180` | Servo 0 = pan (canal 8), 1 = tilt (canal 9) ; 90 = centre de montage | `Command::PointHead` avec `Angle = angle − 90` ; l'autre axe est conservé par la session ; servos 2–7 : non pris en charge |
| `CMD_MODE` | `n` ou mot | `0` manuel (moteurs à 0), `1` lumière, `2` ligne, `3` ultrason ; mots du client PC : `one`→0, `two`→1, `three`→3, `four`→2 | `0` → `Command::Stop` ; `1` → `SetMode(LightFollowing)` ; `2` → `SetMode(LineFollowing)` ; `3` → `SetMode(ObstacleAvoidance)` |
| `CMD_BUZZER` | `0` ou `1` | Buzzer éteint / allumé | `Command::SetBuzzer(bool)` (relayée à `IndicatorObserver`, ADR 0012) |
| `CMD_LED` | `masque#R#G#B`, masque `0..=255`, couleurs `0..=255` | Bit *i* du masque = LED *i* ; appliqué seulement en mode LED 1 | Masque non nul → `Command::SetLeds(Rgb)` sur **toute** la bande ; masque nul → rien |
| `CMD_LED_MOD` | `0..=5` | 0 éteint, 1 manuel, 2 suivi, 3 clignotement, 4 respiration arc-en-ciel, 5 cycle arc-en-ciel | `0` → `SetLeds(Rgb::OFF)` ; `1` → rien ; `2..=5` : non pris en charge |
| `CMD_POWER` | aucun | Demande de la tension batterie | Une réponse `CMD_POWER` avec la télémétrie suivante (≤ `rover.control.telemetry_period`, 500 ms) |
| `CMD_SONIC` | `1` ou `0` (facultatif) | Demande d'une mesure de distance | Abonnement (`1` ou absent) / désabonnement (`0`) aux rapports `CMD_SONIC` périodiques |
| `CMD_LIGHT` | `1` ou `0` (facultatif) | Demande des photorésistances | Abonnement / désabonnement aux rapports `CMD_LIGHT` |
| `CMD_LINE` | `1` ou `0` (facultatif) | Demande des capteurs de ligne (non envoyée par le client PC) | Abonnement / désabonnement aux rapports `CMD_LINE` |

Commandes du client qui ne sont jamais envoyées au serveur (`CMD_CLOSE`, `CMD_LED_TYPE`,
`Start`, `Stop` dans `Client/Command.py`) : inconnues du serveur, refusées
(`ProtocolError::UnknownCommand`).

Les commandes du cœur sans équivalent Freenove (`EmergencyStop`, `Resume`, `Heartbeat`,
`SetMode(Manual)` explicite) ne sont pas accessibles par ce protocole ; elles le seront par le
futur protocole maison (ADR 0009).

### 2.1 Conversions d'unités

```mermaid
flowchart LR
    D["duty -4095..=4095"] -->|"÷ 4095"| S["Speed -1.0..=1.0"]
    A["angle Freenove 0..=180"] -->|"− 90"| G["Angle centré (°)"]
    M["mode 0..3 / one..four"] --> K["Stop / ModeKind"]
    V["Voltage (mV)"] -->|"÷ 1000, 2 décimales"| P["CMD_POWER#7.40"]
    L["Distance (mm)"] -->|"÷ 10, 2 décimales"| C["CMD_SONIC#25.30"]
```

- **Vitesse** : `Speed = duty / 4095` (ADR 0010). Le facteur 0,8 appliqué par le serveur
  Freenove n'est pas reproduit : la limite de vitesse est celle du gouverneur du cœur
  (`rover.safety.max_speed`, 0,8 par défaut), ce qui donne le même résultat à pleine commande.
- **Angle** : 90 est le centre de montage des deux servos (`materiel.md` § 4.3) ; l'inversion du
  servo pan relève du calibrage matériel (`hardware.servos.pan.inverted`). Les limites
  logicielles de la tête (`rover.head`) et le calibrage bornent ensuite l'angle.
- **Mode** : la table des mots est celle de `Message_Parse` (non monotone : `three` → 3,
  `four` → 2), qui associe les boutons M-Free, M-Light, M-Sonic, M-Line aux modes 0, 1, 3, 2.

## 3. Messages émis (rover → client)

| Ligne | Émise quand | Contenu |
|---|---|---|
| `CMD_POWER#v` | après chaque `CMD_POWER` reçu (une fois), et à chaque alerte `RoverEvent::BatteryLow` | Tension batterie filtrée en volts, deux décimales (le client calcule `(v − 7) / 1,40 × 100 %`) |
| `CMD_SONIC#cm` | à chaque télémétrie si abonné et si une distance est connue | Distance en centimètres, deux décimales ; « pas d'écho » n'est pas envoyé |
| `CMD_LIGHT#g#d` | à chaque télémétrie si abonné et si une lecture est connue | Tensions des photorésistances gauche et droite en volts |
| `CMD_LINE#g#c#d` | à chaque télémétrie si abonné et si une lecture est connue | `1` = ligne détectée, `0` sinon |

Le client PC n'interprète que `CMD_SONIC`, `CMD_LIGHT` et `CMD_POWER` (`recvmassage`). La
télémétrie part au rythme de `RoverEvent::Telemetry` (`rover.control.telemetry_period`).

## 4. Flux vidéo (port 8000)

- Chaque image : 4 octets de longueur (`struct.pack('<I', n)`, petit-boutiste), puis `n`
  octets JPEG. Rien d'autre ; le client n'écrit jamais sur ce socket.
- La caméra est démarrée à la connexion d'un client et arrêtée à sa déconnexion, comme le
  serveur de référence (`rpicam-vid` ne tourne que si quelqu'un regarde).
- `Camera::latest_frame()` est interrogée sans blocage ; une image n'est jamais envoyée deux
  fois (comparaison du numéro de séquence) ; cadence plafonnée par `remote.max_frame_rate`
  (30 i/s par défaut, la caméra en produit 15).

## 5. Connexions et sûreté

- **Un client à la fois** par port (`max_clients = 1` chez Freenove) : une connexion
  supplémentaire est acceptée puis fermée aussitôt.
- **Keepalive TCP** : la connexion de commande acceptée reçoit `SO_KEEPALIVE` avec des délais
  courts (`remote.keepalive_idle` 2 s, `remote.keepalive_interval` 1 s,
  `remote.keepalive_count` 3 sondes ; secondes entières, arrondies au-dessus ;
  `keepalive_idle = "0s"` désactive) et un `TCP_USER_TIMEOUT` égal au délai total
  (`idle + interval × count`, 5 s), qui couvre le cas où de la télémétrie attend un
  acquittement (le keepalive ne sonde qu'une connexion inactive). Après une coupure Wi-Fi sans
  fermeture TCP, la lecture échoue alors en quelques secondes au lieu d'attendre
  `remote.idle_timeout`. Ces options sont propres à Linux (`rustix`, sans `unsafe`) : ailleurs
  elles ne sont pas posées et seul le délai d'inactivité protège. Un échec de configuration du
  keepalive est journalisé (`warn`) sans refuser le client.
- **Perte de lien** : déconnexion, erreur de lecture ou d'écriture (y compris l'échec du
  keepalive), ou silence plus long que
  `remote.idle_timeout` (75 s par défaut, `"0s"` = désactivé) → `Command::LinkLost`,
  **réessayée** tant que la file est pleine. Il en va de même pour `Command::Stop`
  (`CMD_MOTOR#0#0#0#0` au relâchement, `CMD_MODE#0`, `CMD_M_MOTOR`, `CMD_CAR_ROTATE`) : le
  client ne l'envoie qu'une fois, la perdre laisserait rouler le rover jusqu'au timeout de
  commande. Les autres commandes sont abandonnées si la file est pleine. Les réessais ne
  bloquent que le thread `remote-cmd`, jamais la boucle de contrôle. Le client interroge la batterie toutes les 60 s : un délai plus court que 60 s
  couperait des connexions saines.
- **Tampon borné** : une ligne de plus de `remote.max_line_bytes` (1024 octets, sans compter
  le `\n` ni un `\r` qui le précède) est signalée une fois puis ignorée jusqu'à son `\n` ; la mémoire reste bornée quoi que le client envoie.
- **Valeurs hors plage refusées**, jamais saturées (`ProtocolError::OutOfRange`) : un ordre
  moteur mal formé ne fait pas bouger le rover. Les erreurs sont journalisées (`warn`) et la
  ligne ignorée, la connexion continue.
- **Aucun blocage de la boucle de contrôle** : file de commandes bornée et `try_send`, file
  d'événements bornée côté `ChannelObserver` (événements perdus comptés).
- **Arrêt** : chaque serveur relit son drapeau d'arrêt au moins une fois par
  `rover.control.period` (lecture avec délai) ; une écriture bloquée est bornée par
  `remote.write_timeout` (1 s).
- **Aucune authentification ni chiffrement** : toute machine qui atteint le port 5000 peut
  piloter le rover. Restreindre `remote.command_address` / `remote.video_address` à une
  interface de confiance ou filtrer par pare-feu (ADR 0009).

Détection d'une connexion à demi ouverte (valeurs par défaut) :

```mermaid
sequenceDiagram
    participant CL as Client Freenove
    participant K as Noyau Linux (socket acceptée)
    participant CS as FreenoveRemoteServer
    participant RT as thread contrôle

    CL->>K: CMD_MOTOR#1500#1500#1500#1500
    K->>CS: lecture
    CS->>RT: Command::Drive
    Note over CL: coupure Wi-Fi, aucun FIN/RST
    Note over K: 2 s sans trafic (keepalive_idle)
    loop 3 sondes, toutes les 1 s
        K--xCL: sonde keepalive sans réponse
    end
    K->>CS: read() → erreur (ETIMEDOUT), ≈ 5 s après le dernier échange
    CS->>RT: Command::LinkLost (réessayée)
```

## 6. Comportement du client et réglages

- Le client PC n'envoie **qu'un** `CMD_MOTOR` à l'appui d'une touche (répétition automatique
  ignorée, `keyPressEvent`) et `CMD_MOTOR#0#0#0#0` au relâchement : **vérifié**. Avec
  `rover.safety.command_timeout` à 500 ms, une touche maintenue arrête le rover au bout de
  0,5 s. Pour ce client, augmenter ce délai (ex. 5 s, comme `config/sim.toml`) ; le relâchement
  et la perte de lien arrêtent toujours le rover.
- Le client n'envoie aucun heartbeat : garder `rover.safety.require_heartbeat = false`.
- **Le client PC démarre en mode roues mecanum** (`Wheel_Flag = 1`, `Rotate_Flag = 1` dans
  `Client/Main.py`) : les touches de déplacement envoient alors `CMD_M_MOTOR` /
  `CMD_CAR_ROTATE`, traduits en `Stop` (§ 7), et **le rover ne bouge pas**. Cliquer d'abord sur
  le bouton `Mecanum_wheels` (`on_btn_wheelchange`), qui devient `Ordinaly_wheels` : le client
  envoie alors `CMD_MOTOR`. **Vérifié** dans le code du client ; l'application mobile reste à
  vérifier.

## 7. Écarts avec le serveur de référence et points incertains

| Sujet | Serveur Freenove | TerraRover | Statut |
|---|---|---|---|
| Format des rapports de distance et de lumière | Le `main.py` relevé envoie `CMD_MODE#3#dist`, `CMD_MODE#2#g#d`, `CMD_MODE#4#a#b#c`, que le client PC relevé **n'affiche pas** (il attend `CMD_SONIC` / `CMD_LIGHT`) | `CMD_SONIC#cm`, `CMD_LIGHT#g#d` (format attendu par le client PC) ; `CMD_LINE#g#c#d` est une extension | **À vérifier** avec la version du client utilisée (et l'application mobile) |
| Requêtes `CMD_SONIC` / `CMD_LIGHT` | Une mesure par requête (et envoi continu dans les modes autonomes) | Abonnement `1`/`0`, rapports à chaque télémétrie | Écart assumé |
| `CMD_LED` | LED sélectionnées par le masque, seulement en mode LED 1 | Couleur appliquée à toute la bande, quel que soit le mode | Limite du port `LedStrip` du cœur (`SetLeds(Rgb)`) |
| `CMD_LED_MOD` 2–5 | Animations | Refusées | Non implémenté |
| `CMD_M_MOTOR`, `CMD_CAR_ROTATE` | Roues mecanum (mode **par défaut** du client PC, § 6) | `Stop` | Le kit visé a des roues classiques ; basculer le client en `Ordinaly_wheels` ; traduction éventuelle en `Wheels` (mélange mecanum appliqué à des roues classiques) **à décider** |
| `CMD_MODE#0` | `car_mode = 1` et moteurs à 0 | `Command::Stop` (retour à `Idle`) | Équivalent |
| Valeurs hors plage | Saturées à ±4095 (`duty_range`), angle non borné | Refusées | Écart de sûreté assumé |
| Tension `CMD_POWER` | `read_adc(2) × 3` (ou × 2), brute | Tension filtrée (médiane glissante, `core::safety`) | Écart assumé |
| Mot inconnu dans un champ | `0` | Erreur | Écart de sûreté assumé |
| Adresse d'écoute | IP de `wlan0` | `remote.command_address` (`0.0.0.0` par défaut ; `127.0.0.1` pour `run --sim` sans `--config`) | Configurable |
