# Protocole TCP du client Freenove

Ce document décrit le protocole parlé par le client de pilotage livré avec le kit Freenove
4WD Smart Car et sa prise en charge par `terrarover-remote` (ADR 0009). Il a été relevé dans le
code de référence Freenove (serveur Python `Code/Server/` : `main.py`, `message.py`,
`command.py`, `tcp_server.py`, `server.py`, `car.py`, `motor.py`, `servo.py`, `led.py` ; client PC
`Code/Client/` : `Main.py`, `Command.py`, `Video.py`). Ce code n'a été que lu, jamais exécuté.

Implémentation : `crates/terrarover-remote/src/freenove/` — `protocol.rs` (analyse et encodage
purs), `command_server.rs` (port 5000), `keepalive.rs` (keepalive TCP du client de commande),
`video_server.rs` (port 8000).

L'API publique d'analyse est `Session::handle_line` (une `Session` par connexion) : elle seule
garde la pose de la tête entre deux `CMD_SERVO`, qui ne déplacent qu'un servo chacun. Il n'existe
volontairement pas de fonction d'analyse sans état rendant une `Command`, qui recentrerait
l'autre axe à chaque message. `parse_message` (sens d'une ligne, sans état) reste disponible.

Coexistence avec le protocole TRP (ADR 0015 § 7) : pendant une session TRP authentifiée, puis
`remote.resume_delay` (30 s) après sa fin, les deux serveurs Freenove sont **suspendus** par
`RemoteArbiter` : clients fermés, nouvelles connexions refusées, aucune commande transmise (ni
`Stop` ni `LinkLost`, la session TRP ayant mis en file son propre `Stop`).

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
    CS->>RT: try_send(Request anonyme : Command::Drive(Wheels))
    CL->>CS: CMD_MOTOR#0#0#0#0 (relâchement)
    CS->>RT: try_send(Request anonyme : Command::Stop)
    RT-->>CS: RoverEvent::Telemetry (canal borné)
    CS-->>CL: CMD_POWER#7.40
    CL--xCS: déconnexion
    CS->>RT: Request anonyme : Command::LinkLost (réessayée jusqu'à acceptation)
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
| `CMD_M_MOTOR` | `angle1#vitesse1#angle2#vitesse2`, angles `-180..=180` (degrés), vitesses `0..=4095` | Roues mecanum : stick gauche = translation (angle depuis l'avant, positif à gauche), stick droit = rotation (seule sa composante latérale compte) ; mélange de `Server/main.py` | Mélange Freenove recalculé, saturé à ±4095 par roue, puis **moyenne par côté** → `Command::Drive(DriveCommand::Wheels(WheelSpeeds::sides(…)))` ; moyenne nulle des deux côtés → `Command::Stop` (§ 2.2) |
| `CMD_CAR_ROTATE` | mêmes champs que `CMD_M_MOTOR` ; plages vérifiées seulement si `vitesse2 = 0` | Mode « Rotate-Off » du client : `vitesse2 = 0` → même mélange que `CMD_M_MOTOR` ; sinon thread `Car.mode_rotate` (rotation continue avec dérive, jusqu'à l'ordre suivant) | `vitesse2 = 0` → comme `CMD_M_MOTOR` ; **sinon `Command::Stop`**, quelles que soient les valeurs des autres champs (rotation continue non reproduite, § 2.2) |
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

### 2.2 Ordres mecanum sur roues classiques (`CMD_M_MOTOR`, `CMD_CAR_ROTATE`)

Le client PC démarre en mode roues mecanum (§ 6) ; le kit visé a des roues classiques. Les
ordres mecanum sont donc **convertis** (décision de l'utilisateur, 2026-12-07), dans
`remote::freenove::protocol` (`MecanumOrder`) :

1. **Mélange Freenove** (branche `CMD_M_MOTOR` de `Server/main.py`, recopiée expression par
   expression, y compris la troncature vers zéro de `int()`) :
   `LX = −int(v1·sin a1)`, `LY = int(v1·cos a1)`, `RX = int(v2·sin a2)` ;
   `AvG = LY + LX − RX`, `ArG = LY − LX − RX`, `AvD = LY − LX + RX`, `ArD = LY + LX + RX`
   (ordre `set_motor_model` : avant gauche, arrière gauche, avant droit, arrière droit).
2. **Saturation à ±4095 par roue**, comme `Ordinary_Car.duty_range` : on garde les vitesses
   qu'atteindrait réellement une voiture mecanum.
3. **Moyenne par côté** : un châssis classique (« skid-steer ») ne peut réaliser que la moyenne
   des deux roues d'un côté. Avant, arrière et virages sur place (roues d'un côté égales) sont
   reproduits exactement ; une translation latérale pure (roues d'un côté opposées) donne 0
   → `Command::Stop` ; une diagonale (une roue sur deux) donne une marche avant ou arrière
   réduite. `Speed = (avant + arrière) / (2 × 4095)`.

Valeurs exactes envoyées par `Client/Main.py` (mode par défaut, `Wheel_Flag = 1`,
`Rotate_Flag = 1`), vérifiées par les tests unitaires de `protocol.rs` :

| Touche (méthode du client) | Ligne envoyée | Roues Freenove (AvG, ArG, AvD, ArD) | Traduction TerraRover (gauche, droite) |
|---|---|---|---|
| W (`on_btn_ForWard`) | `CMD_M_MOTOR#0#1500#0#0` | 1500, 1500, 1500, 1500 | `Wheels` 1500/4095, 1500/4095 (avant, ≈ 37 %) |
| S (`on_btn_BackWard`) | `CMD_M_MOTOR#180#1500#0#0` | −1500 ×4 | `Wheels` −1500/4095, −1500/4095 (arrière) |
| Maj+A (`on_btn_Turn_Left`) | `CMD_M_MOTOR#0#0#90#1500` | −1500, −1500, 1500, 1500 | `Wheels` −1500/4095, 1500/4095 (rotation sur place à gauche) |
| Maj+D (`on_btn_Turn_Right`) | `CMD_M_MOTOR#0#0#-90#1500` | 1500, 1500, −1500, −1500 | `Wheels` 1500/4095, −1500/4095 (rotation sur place à droite) |
| A (`on_btn_Moveleft`) | `CMD_M_MOTOR#90#1500#0#0` | −1500, 1500, 1500, −1500 | moyennes 0 → `Stop` (translation impossible) |
| D (`on_btn_Moveright`) | `CMD_M_MOTOR#-90#1500#0#0` | 1500, −1500, −1500, 1500 | moyennes 0 → `Stop` |
| Q (`on_btn_Dialeft`) | `CMD_M_MOTOR#45#1500#0#0` | 0, 2120, 2120, 0 | `Wheels` 1060/4095 des deux côtés (avant réduit, ≈ 26 %) |
| E (`on_btn_Diaright`) | `CMD_M_MOTOR#-45#1500#0#0` | 2120, 0, 0, 2120 | `Wheels` 1060/4095 des deux côtés |
| Z (`on_btn_Diad_left`) | `CMD_M_MOTOR#135#1500#0#0` | −2120, 0, 0, −2120 | `Wheels` −1060/4095 des deux côtés (arrière réduit) |
| X (`on_btn_Diad_right`) | `CMD_M_MOTOR#-135#1500#0#0` | 0, −2120, −2120, 0 | `Wheels` −1060/4095 des deux côtés |
| relâchement (`on_btn_Stop`, `M_Stop`) | `CMD_M_MOTOR#0#0#0#0` | 0 ×4 | `Stop` |

Mode « Rotate-Off » (`Rotate_Flag = 0`) : W, S, A, D, Q, E, Z et X envoient
`CMD_CAR_ROTATE#0#0#angle#1500` (angle 0, 180, 90, −90, 135 ou −135) → **`Stop`** ; Maj+A et
Maj+D envoient toujours `CMD_M_MOTOR` (tableau ci-dessus) ; le relâchement envoie
`CMD_CAR_ROTATE#0#0#0#0` → `Stop`. Pourquoi la rotation continue n'est pas reproduite :
`Car.mode_rotate` tourne à 2000 en faisant pivoter la direction de translation de 5° toutes
les quelques millisecondes (dérive en ligne droite pendant la rotation) dans un thread du
serveur, jusqu'à l'ordre suivant. Sur roues classiques, il n'en resterait qu'un pivot dans le
sens trigonométrique **quelle que soit la touche** (avant, arrière, diagonales), mouvement
inattendu ; et ce mouvement serait produit par le serveur sans ordre de l'opérateur, ce que
le modèle de commande du cœur exclut (un ordre de conduite par message, borné par
`command_timeout`).

```mermaid
flowchart LR
    O["CMD_M_MOTOR#a1#v1#a2#v2"] --> V{"a ∈ -180..=180<br/>v ∈ 0..=4095 ?"}
    V -->|non| E["ProtocolError::OutOfRange<br/>(ligne ignorée)"]
    V -->|oui| M["Mélange Freenove<br/>AvG, ArG, AvD, ArD"]
    M --> C["Saturation ±4095 par roue"]
    C --> A["Moyenne par côté<br/>gauche, droite"]
    A -->|"0 et 0"| S["Command::Stop"]
    A -->|sinon| W["Drive(Wheels::sides)"]
    R["CMD_CAR_ROTATE"] --> V2{"v2 = 0 ?"}
    V2 -->|oui| V
    V2 -->|"non (rotation continue)"| S
```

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
  (`CMD_MOTOR#0#0#0#0` et `CMD_M_MOTOR#0#0#0#0` au relâchement, `CMD_MODE#0`, translation
  latérale, `CMD_CAR_ROTATE`) : le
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
  ignorée, `keyPressEvent`) et `CMD_MOTOR#0#0#0#0` au relâchement : **vérifié**. C'est
  pourquoi `rover.safety.command_timeout` vaut **5 s** par défaut (décision de l'utilisateur,
  2026-12-07, ADR 0014) : une touche maintenue roule au plus 5 s, puis le rover s'arrête
  jusqu'au prochain appui ; le relâchement et la perte de lien arrêtent toujours le rover.
- Le client n'envoie aucun heartbeat : garder `rover.safety.require_heartbeat = false`.
- **Le client PC démarre en mode roues mecanum** (`Wheel_Flag = 1`, `Rotate_Flag = 1` dans
  `Client/Main.py`) : les touches de déplacement envoient alors `CMD_M_MOTOR`, **converti en
  conduite classique** (§ 2.2) ; il n'est donc plus nécessaire de basculer le client en
  `Ordinaly_wheels` (bouton `Mecanum_wheels`, `on_btn_wheelchange`), qui envoie `CMD_MOTOR` et
  reste utilisable. Différences visibles en mode mecanum : A et D (translation latérale)
  arrêtent le rover, Q/E/Z/X roulent en avant ou en arrière à vitesse réduite. Ne pas activer
  « Rotate-Off » (`on_btn_rotate`) : les touches y envoient `CMD_CAR_ROTATE`, qui arrête le
  rover (§ 2.2). **Vérifié** dans le code du client ; l'application mobile reste à vérifier.

## 7. Écarts avec le serveur de référence et points incertains

| Sujet | Serveur Freenove | TerraRover | Statut |
|---|---|---|---|
| Format des rapports de distance et de lumière | Le `main.py` relevé envoie `CMD_MODE#3#dist`, `CMD_MODE#2#g#d`, `CMD_MODE#4#a#b#c`, que le client PC relevé **n'affiche pas** (il attend `CMD_SONIC` / `CMD_LIGHT`) | `CMD_SONIC#cm`, `CMD_LIGHT#g#d` (format attendu par le client PC) ; `CMD_LINE#g#c#d` est une extension | **À vérifier** avec la version du client utilisée (et l'application mobile) |
| Requêtes `CMD_SONIC` / `CMD_LIGHT` | Une mesure par requête (et envoi continu dans les modes autonomes) | Abonnement `1`/`0`, rapports à chaque télémétrie | Écart assumé |
| `CMD_LED` | LED sélectionnées par le masque, seulement en mode LED 1 | Couleur appliquée à toute la bande, quel que soit le mode | Limite du port `LedStrip` du cœur (`SetLeds(Rgb)`) |
| `CMD_LED_MOD` 2–5 | Animations | Refusées | Non implémenté |
| `CMD_M_MOTOR` | Roues mecanum (mode **par défaut** du client PC, § 6) ; pas de facteur 0,8 | Mélange Freenove, saturation par roue, moyenne par côté → `Wheels` ou `Stop` (§ 2.2) | Décidé (utilisateur, 2026-12-07) ; translation latérale → `Stop` |
| `CMD_CAR_ROTATE` avec `vitesse2 ≠ 0` | Thread de rotation continue (`Car.mode_rotate`), compensé par la tension batterie | `Stop` | Écart de sûreté assumé (§ 2.2) |
| Plages de `CMD_M_MOTOR` / `CMD_CAR_ROTATE` | Angles quelconques, vitesses non bornées (saturées par roue) | Angles `-180..=180`, vitesses `0..=4095`, sinon refus (ligne ignorée) ; exception : `CMD_CAR_ROTATE` avec `vitesse2 ≠ 0` → `Stop` sans vérifier les autres champs, pour ne jamais ignorer un ordre d'arrêt | Écart de sûreté assumé ; vitesses négatives jamais envoyées par le client PC, **à vérifier** pour l'application mobile |
| `CMD_MODE#0` | `car_mode = 1` et moteurs à 0 | `Command::Stop` (retour à `Idle`) | Équivalent |
| Valeurs hors plage | Saturées à ±4095 (`duty_range`), angle non borné | Refusées | Écart de sûreté assumé |
| Tension `CMD_POWER` | `read_adc(2) × 3` (ou × 2), brute | Tension filtrée (médiane glissante, `core::safety`) | Écart assumé |
| Mot inconnu dans un champ | `0` | Erreur | Écart de sûreté assumé |
| Adresse d'écoute | IP de `wlan0` | `remote.command_address` (`0.0.0.0` par défaut ; `127.0.0.1` pour `run --sim` sans `--config`) | Configurable |
