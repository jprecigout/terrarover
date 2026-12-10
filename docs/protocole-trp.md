# Protocole TRP (TerraRover Protocol)

Ce document décrit le protocole parlé entre la page de pilotage (navigateur) et le rover. Les
raisons des choix sont dans l'ADR 0015 (et l'ADR 0016 pour la corrélation des ordres) ; ce
document décrit **le protocole tel qu'il est mis en œuvre**. En cas de doute, les types de
`crates/terrarover-trp/src/wire.rs` font foi.

Implémentation :

| Partie | Emplacement |
|---|---|
| Types de fil, encodage, session Noise, découpage vidéo (sans E/S, compilé pour le rover et pour le navigateur) | `crates/terrarover-trp/src/` — `wire.rs`, `codec.rs`, `crypto.rs`, `session.rs`, `video.rs` |
| Serveur HTTPS, fichiers statiques, montée en WebSocket, poignée de main | `crates/terrarover-remote/src/web/` |
| Sessions établies (commande, vidéo), délais, homme mort, acquittements | `crates/terrarover-remote/src/trp/` |
| Arbitre Freenove/TRP, caméra partagée | `crates/terrarover-remote/src/{arbiter.rs, camera.rs}` |
| Client navigateur : règles du client en Rust (WebAssembly), page `www/` | `crates/terrarover-pilot-web/` |

Mise en service (clé, certificat, activation, mode d'emploi de la page) : `deploiement.md`
§ 2 bis. Configuration : section `[trp]` de `config/terrarover.example.toml`.

## 1. Vue d'ensemble

Le rover sert lui-même la page et son module WebAssembly, puis les deux sessions TRP, sur
**un seul port HTTPS** (8443 par défaut). Chaque session est une WebSocket ; chaque message
WebSocket binaire est un message Noise chiffré avec une clé partagée (PSK).

```mermaid
flowchart TB
    subgraph PILE["Empilement d'une session"]
        direction TB
        F["Frame { seq, message } — postcard"]
        N["Noise NNpsk0 (ChaChaPoly, BLAKE2s, X25519) — un message par trame"]
        W["WebSocket, messages binaires (tungstenite)"]
        T["TLS 1.2 ou 1.3 (rustls) — certificat du rover"]
        C["TCP, port 8443"]
        F --> N --> W --> T --> C
    end
```

| Couche | Rôle | Ce qu'elle ne fait pas |
|---|---|---|
| TLS | Intégrité de la page et du WebAssembly, contexte sécurisé (manette), chiffrement | N'authentifie pas le client |
| Noise `NNpsk0` | Authentification mutuelle par la PSK, clés éphémères par session, ordre et anti-rejeu | Ne protège pas le code de la page |
| `Frame` | Numérotation (corrélation des acquittements), messages typés et bornés | — |

Deux sessions indépendantes, chacune avec sa propre poignée de main sur la même PSK :

| Chemin | Canal (`Hello.channel`) | Contenu | Thread du rover |
|---|---|---|---|
| `/trp/control` | `Control` | ordres, acquittements, heartbeat, événements | `remote-trp-ctl` |
| `/trp/video` | `Video` | images JPEG découpées, heartbeat | `remote-trp-video` |

La vidéo a sa propre connexion pour qu'une image ne retarde jamais un `Ping` ou un `Stop`
(blocage en tête de file TCP).

## 2. Transport HTTPS

Serveur `remote::web` (thread `remote-web`) : synchrone, **une connexion à la fois**, sockets
bloquants avec délais.

| Requête | Réponse |
|---|---|
| `GET /` et les fichiers de la page (`style.css`, `app.js`, glue JavaScript, module `application/wasm`) | `200`, fichiers intégrés au binaire (`include_bytes!`) ; page provisoire si le binaire a été construit sans `scripts/build-pilot-web.sh` |
| `GET /trp/control`, `GET /trp/video` avec `Upgrade: websocket` | `101`, puis poignée de main Noise sur la WebSocket |
| Autre chemin | `404` |
| Autre méthode que `GET` | `405` |
| Montée en WebSocket sans `Origin` égal à `https://<Host>` | `403` |
| `Sec-WebSocket-Version` autre que 13 | `426`, avec `Sec-WebSocket-Version: 13` |
| Montée en WebSocket incomplète (`Upgrade`, `Connection`, `Sec-WebSocket-Key` absente ou mal formée), version HTTP autre que 1.1, octets après l'en-tête, en-tête trop long (`trp.web.max_request_bytes`, 8 Kio), `Host` ou `Origin` répété | `400`, connexion fermée |

Une seule requête par connexion : toute réponse autre que `101` ferme la connexion
(`Connection: close`). Chaque réponse HTTP (hors `101`) porte ces en-têtes :

```text
Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval';
    connect-src 'self'; img-src 'self' blob:; frame-ancestors 'none'; base-uri 'none';
    form-action 'none'
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
Cache-Control: no-store
```

- **`Origin`** : un autre site ouvert dans le navigateur ne peut pas ouvrir de session
  (détournement de WebSocket inter-sites) ; la PSK reste exigée de toute façon.
- **Délai global de poignée de main** (`trp.handshake_timeout`, 2 s) : de la connexion TCP à la
  reprise de la session par son thread, toutes lectures et écritures comprises (protection
  contre un client qui envoie un octet à la fois).
- **Attente après un échec** : tout échec **après** la montée en WebSocket (mauvaise clé, message
  altéré, `Hello` invalide, silence, message non binaire) impose à l'adresse IP une attente de 1 s, doublée à
  chaque échec jusqu'à 30 s (IPv6 comptée par préfixe /64, 256 adresses suivies au plus). Une
  adresse en attente est fermée avant TLS. Un échec TLS ou HTTP ne compte pas.

## 3. Clé partagée et poignée de main Noise

### 3.1 Clé

- 32 octets aléatoires, échangés en **base64** (44 caractères) : `terrarover keygen`.
- Rover : fichier `trp.psk_file`, sans aucun droit pour le groupe ni les autres (`0600`
  conseillé) et dans un dossier non modifiable par d'autres comptes ; sinon le service refuse
  de démarrer.
- Navigateur : saisie à la première connexion, gardée dans `localStorage` seulement après une
  session ouverte avec elle et si l'utilisateur l'a demandé.

### 3.2 Poignée de main

Motif `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s` (crate `snow`) :

```text
-> psk, e        message 1, client → rover (charge utile vide, chiffrée avec la PSK)
<- e, ee         message 2, rover → client (charge utile vide)
```

Un client qui n'a pas la bonne clé échoue dès le message 1 : le rover ferme la WebSocket
**sans aucun message TRP**. Le navigateur ne peut donc pas distinguer une mauvaise clé d'un rover
injoignable ou d'un certificat refusé, et redemande la clé (§ 9.3).

Le message 1 peut être rejoué par un tiers qui l'a capté. Le rover ne tient la session pour
**authentifiée** qu'après avoir déchiffré le premier message de transport du client, le `Hello`,
que seul un détenteur de la PSK peut produire. Rien ne change sur le rover (arbitre, caméra,
Freenove) avant ce `Hello`.

```mermaid
sequenceDiagram
    autonumber
    participant N as Navigateur
    participant W as remote-web
    participant S as thread de session
    N->>W: TLS, GET /trp/control (Upgrade, Origin)
    W-->>N: 101 Switching Protocols
    N->>W: Noise message 1 (psk, e)
    W-->>N: Noise message 2 (e, ee)
    N->>W: Frame 1 : Hello { versions, channel, takeover }
    Note over W: session authentifiée
    alt version commune et canal libre (ou takeover)
        W->>S: session remise (file de capacité 1)
        S-->>N: Frame 1 : Welcome { version, timing }
    else pas de version commune
        W-->>N: Frame 1 : Goodbye(UnsupportedVersion)
    else canal du Hello différent du chemin
        W-->>N: Frame 1 : Goodbye(ProtocolError)
    else canal occupé, sans takeover
        W-->>N: Frame 1 : Goodbye(Busy)
    else pas de thread de session (ex. pas de caméra)
        W-->>N: Frame 1 : Goodbye(Shutdown)
    end
```

Une trame 1 indéchiffrable, indécodable, mal numérotée ou qui n'est pas un `Hello` est traitée
comme une mauvaise clé : fermeture **sans** `Goodbye`, et l'échec compte pour l'attente imposée
à l'adresse (§ 2). Aucun de ces refus ne change quoi que ce soit sur le rover.

## 4. Trames

```text
message WebSocket binaire = un message Noise (≤ 65 535 octets, dont 16 d'étiquette)
clair = postcard(Frame { seq: u32, message: ClientMessage | ServerMessage })
```

- **postcard** 1.x ([spécification du format](https://postcard.jamesmunns.com/wire-format)) :
  aucun nom de champ, champs dans l'ordre de déclaration ; `u16` et `u32` en varint, `i16`
  (`Permille`, `HeadDegrees`) en varint zigzag ; `u8` et `bool` sur un octet ; `Option` = un
  octet 0 ou 1 puis la valeur ; `Vec<u8>` = longueur en varint puis les octets ; `VersionRange`
  = deux varints (`min`, `max`) ; `enum` = **indice** de la variante (varint) suivi de ses
  champs. Décodage **strict** : des octets en trop sont une erreur.
- Exemples (clair, avant chiffrement ; vérifiés dans les deux sens par un test de `terrarover-trp`) :

  | Trame | Octets |
  |---|---|
  | `Frame { seq: 1, Hello { versions: (1, 1), channel: Control, takeover: false } }` | `01 00 01 01 00 00` |
  | `Frame { seq: 1, Welcome { version: 1, timing: (200, 1000, 300) } }` | `01 00 01 C8 01 E8 07 AC 02` |
  | `Frame { seq: 2, Ping { client_ms: 42 } }` | `02 0B 2A` |
  | `Frame { seq: 5, Drive { throttle: -1000, turn: 0 } }` | `05 01 CF 0F 00` |

- **Numérotation** : dans chaque sens d'une session, les trames sont numérotées 1, 2, 3… sans
  trou. Le `Hello` est la trame 1 du client ; le `Welcome` (ou le `Goodbye` de refus) est la
  trame 1 du rover. Tout écart est une erreur. Noise refuse déjà une trame rejouée, supprimée,
  réordonnée ou altérée (nonce implicite) : un écart ne peut venir que d'un pair défaillant.
- **Valeurs bornées** refusées au décodage, jamais saturées (`Permille`, `HeadDegrees`,
  `VersionRange`).
- **Toute erreur est fatale** : déchiffrement, décodage, numérotation, message inattendu ou hors
  canal. Dans une session ouverte, le rover envoie `Goodbye(ProtocolError)` s'il peut encore
  l'écrire, puis ferme ; en trame 1, voir § 3.2.
- Messages WebSocket : un message texte ferme la session côté rover (comme un message
  inattendu) et est ignoré par la page ; les Ping et Pong WebSocket sont traités par la bibliothèque
  WebSocket mais ne repoussent **pas** l'échéance de lien (seules les trames TRP comptent).

## 5. Ouverture : `Hello` et `Welcome`

| Champ de `Hello` | Type | Sens |
|---|---|---|
| `versions` | `(u16, u16)` | Versions acceptées par le client, `min ≤ max` (aujourd'hui `(1, 1)`) |
| `channel` | `Channel` : `Control` (0), `Video` (1) | Doit correspondre au chemin (`/trp/control`, `/trp/video`), sinon `Goodbye(ProtocolError)` |
| `takeover` | `bool` | Remplacer la session ouverte du même canal au lieu d'être refusé `Busy` |

Le rover retient la **plus haute version commune**. Le client refuse une version qu'il n'a pas
proposée.

| Champ de `Welcome` | Type | Défaut | Configuration |
|---|---|---|---|
| `version` | `u16` | 1 | — |
| `timing.ping_period_ms` | `u16` | 200 | `trp.ping_period` |
| `timing.link_timeout_ms` | `u16` | 1 000 | `trp.link_timeout` |
| `timing.drive_refresh_ms` | `u16` | 300 | `trp.drive_refresh` |

Les délais sont bornés à 65 535 ms ; `ping_period` vaut au plus la moitié de `link_timeout`
(un seul `Ping` en retard ne ferme pas la session).

**Une seule session par canal.** Sans `takeover`, une seconde session reçoit `Goodbye(Busy)`.
Avec `takeover`, le thread de session envoie `Goodbye(Replaced)` à l'ancienne puis accueille la
nouvelle ; pour la commande, l'ancienne met `LinkLost` en file et la nouvelle un `Stop` : le
rover repart de `Idle`. Une session qui attend déjà sa remise compte comme occupante.

## 6. Session de commande

### 6.1 Navigateur → rover (`ClientMessage`)

| Indice | Message | Champs | Acquitté | Effet sur le rover |
|---|---|---|---|---|
| 0 | `Hello` | voir § 5 | — | Seulement en trame 1 ; ensuite : `Goodbye(ProtocolError)` |
| 1 | `Drive` | `throttle`, `turn` : `Permille` (`-1000..=1000`, millièmes de pleine puissance ; `throttle` > 0 = avant, `turn` > 0 = rotation antihoraire) | non | Conduite arcade ; arme l'homme mort si non nulle (§ 8) |
| 2 | `Wheels` | `left`, `right` : `Permille` | non | Puissance par côté ; comme `Drive` |
| 3 | `Stop` | — | oui | Fin de la conduite, retour à `Idle` |
| 4 | `SetMode` | `Mode` | oui | Change de mode |
| 5 | `PointHead` | `pan`, `tilt` : `HeadDegrees` (`-90..=90` degrés ; > 0 = gauche, haut) | oui | Oriente la tête (le rover applique aussi ses limites `rover.head`) |
| 6 | `SetBuzzer` | `bool` | oui | Relayé à l'observateur des indicateurs |
| 7 | `SetLeds` | `Rgb { red, green, blue }` (`u8`) | oui | Relayé à l'observateur des indicateurs |
| 8 | `EmergencyStop` | — | oui | Arrêt d'urgence (`Halted(EmergencyStop)`) |
| 9 | `Resume` | — | oui | Sort de l'arrêt si sa cause a disparu |
| 10 | `Subscribe` | `telemetry: bool` | non | Télémétrie périodique envoyée ou non (envoyée par défaut) |
| 11 | `Ping` | `client_ms: u32` (horloge du client) | non | Répondu par `Pong` |
| 12 | `Goodbye` | — | non | Fin ordonnée : `Goodbye(ClientRequest)`, puis fermeture |

### 6.2 Rover → navigateur (`ServerMessage`)

| Indice | Message | Champs | Quand |
|---|---|---|---|
| 0 | `Welcome` | `version`, `timing` | Trame 1 d'une session acceptée |
| 1 | `Ack` | `seq: u32`, `outcome: AckOutcome` | Immédiatement, pour chaque ordre acquitté (§ 7) |
| 2 | `Outcome` | `seq: u32`, `verdict: Verdict` | Quand la machine d'états du rover a traité l'ordre |
| 3 | `Pong` | `client_ms` (écho), `state: State` | En réponse à chaque `Ping` ; `state` = dernier état connu par la session (`Other` avant le premier événement) |
| 4 | `Event` | `Event` | Changement d'état, télémétrie (si abonné), règle de sûreté, batterie faible |
| 5 | `Video` | `VideoChunk` | Canal vidéo seulement (§ 10) |
| 6 | `Goodbye` | `GoodbyeReason` | Dernier message d'une session (§ 9) |

`Event` :

| Indice | Variante | Champs |
|---|---|---|
| 0 | `StateChanged` | `from: State`, `to: State` |
| 1 | `Telemetry` | `Telemetry` (au plus toutes les 500 ms, `rover.control.telemetry_period`) |
| 2 | `SafetyTripped` | `Trip` |
| 3 | `BatteryLow` | `battery_mv: u16` |

`Telemetry` : `state: State`, `battery_mv: Option<u16>` (tension filtrée), `range: Range`,
`line: Option<Line>` (`left`, `center`, `right` : `bool`), `left` et `right` : `Permille`
(puissance appliquée à chaque côté). Les photorésistances ne sont pas transmises en version 1.

### 6.3 Types énumérés

Les indices sont ceux de l'encodage postcard ; ils ne changent jamais (§ 11).

| Type | Variantes (indice) |
|---|---|
| `Mode` | `Manual` (0), `ObstacleAvoidance` (1), `LineFollowing` (2), `LightFollowing` (3) |
| `State` | `Booting` (0), `Idle` (1), `Active(Mode)` (2), `Halted(HaltCause)` (3), `ShuttingDown` (4), `Other` (5) |
| `HaltCause` | `EmergencyStop` (0), `Fault` (1), `BatteryCritical` (2), `LoopStalled` (3), `Other` (4) |
| `Range` | `Unknown` (0), `NoEcho` (1), `Millimetres(u16)` (2) |
| `Trip` | `CommandTimeout` (0), `LinkTimeout` (1), `LoopStalled` (2), `BatteryCritical` (3), `Other` (4) |
| `AckOutcome` | `Queued` (0), `Refused(Refusal)` (1) |
| `Refusal` | `QueueFull` (0), `InvalidValue` (1), `Unsupported` (2) |
| `Verdict` | `Accepted` (0), `Rejected(Rejection)` (1) |
| `Rejection` | `NotAllowedInState` (0), `HeadBusy` (1), `HaltCauseActive` (2), `Other` (3) |
| `GoodbyeReason` | `UnsupportedVersion` (0), `Busy` (1), `Replaced` (2), `LinkTimeout` (3), `ProtocolError` (4), `Shutdown` (5), `ClientRequest` (6) |
| `Channel` | `Control` (0), `Video` (1) |

Les variantes `Other` sont émises par le rover pour une valeur du cœur qui n'a pas d'équivalent
dans la version négociée : un pair ne reçoit jamais une variante qu'il ne connaît pas.
`State::Other` signifie aussi « état encore inconnu » : `Pong` avant le premier `StateChanged` ou
la première télémétrie, et
toujours sur la session vidéo.

## 7. Acquittements

Deux niveaux (ADR 0015 § 6, ADR 0016), corrélés par le **numéro de trame** de l'ordre :

```mermaid
sequenceDiagram
    participant N as Navigateur
    participant C as remote-trp-ctl
    participant R as thread control (Rover)
    N->>C: Frame 7 : SetMode(LineFollowing)
    C->>R: try_send(Request { id, SetMode })
    C-->>N: Ack { seq 7, Queued }
    R-->>C: CommandOutcome { id, Ok }
    C-->>N: Outcome { seq 7, Accepted }
```

| Niveau | Message | Sens |
|---|---|---|
| 1 | `Ack { seq, Queued }` | Ordre valide, déposé dans la file de commandes |
| 1 | `Ack { seq, Refused(QueueFull) }` | File pleine ou fermée : l'ordre est abandonné, aucun `Outcome` ne suivra |
| 2 | `Outcome { seq, Accepted }` | Accepté par la machine d'états (pour `SetBuzzer` et `SetLeds` : relayé à l'observateur, pas forcément appliqué) |
| 2 | `Outcome { seq, Rejected(raison) }` | Refusé par la machine d'états |

- Ordres acquittés : `Stop`, `SetMode`, `PointHead`, `SetBuzzer`, `SetLeds`, `EmergencyStop`,
  `Resume`.
- `Stop` et `EmergencyStop` sont d'abord réessayés pendant au plus `link_timeout`. Ils reçoivent
  `Refused(QueueFull)` seulement si la file reste pleine aussi longtemps (boucle de contrôle
  bloquée, relayée par le chien de garde du cœur, ADR 0011), si le service s'arrête ou si la
  boucle de contrôle a disparu. Un client doit alors tenir l'arrêt pour **non garanti** et
  l'afficher.
- `Drive` et `Wheels` forment un flux remplacé à 10 Hz : ni `Ack` ni `Outcome`. File pleine :
  l'ordre est abandonné et journalisé, sans `Ack` (le suivant le remplace). La télémétrie
  montre ce qui est appliqué.
- `InvalidValue` et `Unsupported` sont réservés : en version 1, une valeur hors plage est
  refusée au décodage et ferme la session.
- **Pas de réémission** : sur TCP + Noise, une trame ne peut pas se perdre sans fermer la
  session.
- **Un ordre `Queued` peut ne jamais recevoir d'`Outcome`** : le rover garde au plus 64 ordres
  en attente de résultat (au-delà, le plus ancien est oublié), et un événement (`Outcome`,
  `StateChanged`, télémétrie) est perdu si la file d'événements de la session est pleine
  (`try_send`, ADR 0015 § 9). Un client ne l'attend pas indéfiniment : il relit l'état dans
  `Pong` et la télémétrie. La page garde ses 64 derniers ordres en attente, sans délai.

## 8. Délais et sûreté

| Mécanisme | Défaut | Côté | Déclencheur | Effet |
|---|---|---|---|---|
| Heartbeat | `Ping` toutes les 200 ms | client | — | Toute trame valide repousse l'échéance de lien, des deux côtés |
| Délai de lien | 1 s | rover | Aucune trame valide pendant `link_timeout` | `Goodbye(LinkTimeout)`, `LinkLost` mis en file : le rover s'arrête |
| Délai de lien | 1 s (`Welcome`) | client | Aucune trame valide du rover pendant `link_timeout` | « Lien perdu », session abandonnée, reconnexion (§ 9.3) |
| Homme mort | 300 ms | rover | Dernier ordre = conduite non nulle, non répété depuis `drive_refresh` | `Stop` (réessayé) ; la session reste ouverte |
| Répétition | `drive_refresh / 3`, bornée à [20 ms, 100 ms] | client | Commande tenue | L'ordre de conduite est renvoyé tel quel |
| Ouverture | 2 s (rover), 5 s (client) | les deux | `Hello` / `Welcome` trop tardif | Connexion fermée |

**Homme mort (rover).** Armé par un ordre de conduite non nul ; désarmé par un relâchement
(conduite nulle) **mis en file**, ou par un ordre mis en file qui met fin à la conduite
manuelle (`Stop`, `EmergencyStop`, `SetMode` d'un mode autonome). Klaxon, LED, tête, `Resume`
et `SetMode(Manual)` le laissent armé.

**Règles du client** (obligatoires pour tout client ; celles de la page sont dans
`terrarover-pilot-web`, testées) :

- répéter l'ordre de conduite tenu à la période ci-dessus ; un ordre **modifié** part au plus
  toutes les demi-périodes, le dernier l'emportant, sauf le départ depuis le repos et le
  relâchement (un `Drive` nul, envoyé une fois), jamais retardés ;
- **commandes au repos d'abord** : après l'ouverture, un `Stop`, un `EmergencyStop`, un
  `SetMode` autonome, un `StateChanged` vers un autre état que `Active(Manual)`, une télémétrie
  `Halted` ou `ShuttingDown`, **ou un ordre tenu non envoyé depuis plus que `drive_refresh`**
  (page figée), aucun ordre de conduite n'est envoyé avant un relâchement des commandes ;
- envoyer `Ping` aussi sur la session vidéo ;
- page masquée : `Stop`, puis `Goodbye` sur les deux sessions et fermeture.

```mermaid
stateDiagram-v2
    [*] --> Ouverte : Welcome (Stop déjà mis en file)
    Ouverte --> Conduite : Drive / Wheels non nul
    Conduite --> Conduite : répétition < drive_refresh
    Conduite --> Ouverte : relâchement, Stop, arrêt d'urgence, mode autonome
    Conduite --> Ouverte : homme mort (Stop)
    Ouverte --> [*] : Goodbye, délai de lien, erreur, remplacement, arrêt
    Conduite --> [*] : Goodbye, délai de lien, erreur, remplacement, arrêt
    note right of Conduite
        Toute fin de session :
        LinkLost mis en file (SessionGuard)
        avant le Goodbye
    end note
```

Bornes du risque résiduel : ADR 0015, Conséquences (0,3 s pour une page figée, 1 s pour un lien
coupé, ≈ 0,1 s pour une déconnexion franche ou une trame altérée).

## 9. Fin de session

### 9.1 Raisons

| `GoodbyeReason` | Émis par le rover quand | Effet sur le rover (session de commande ; une session vidéo ne fait que rendre la caméra) |
|---|---|---|
| `UnsupportedVersion` | Aucune version commune (au `Hello`) | Aucun |
| `Busy` | Canal occupé, sans `takeover` | Aucun |
| `Replaced` | Une session avec `takeover` prend la place | `LinkLost` de l'ancienne, puis `Stop` de la nouvelle |
| `LinkTimeout` | Silence au-delà de `link_timeout` | `LinkLost` |
| `ProtocolError` | Trame invalide, `Hello` répété, message texte ou hors canal, dans une session ouverte | `LinkLost` |
| `ProtocolError` | Canal du `Hello` différent du chemin (trame 1, refus) | Aucun |
| `Shutdown` | Arrêt du service | `LinkLost` (commande) |
| `Shutdown` | Pas de thread pour ce canal, ex. pas de caméra (trame 1, refus) | Aucun |
| `Shutdown` | Commande : `Stop` d'ouverture impossible à mettre en file (file pleine pendant `link_timeout`, arrêt du service ou boucle de contrôle disparue ; trame 1, au lieu du `Welcome`) | Aucun `LinkLost` ; Freenove reste suspendu comme après toute session (§ 9.2) |
| `Shutdown` | Vidéo : la caméra refuse de démarrer (trame 2, après le `Welcome`) | Aucun |
| `ClientRequest` | Réponse au `Goodbye` du client | `LinkLost` |

Le `Goodbye` est écrit au mieux (délai d'écriture 1 s) : une session peut aussi finir par une
simple fermeture de la connexion. Côté rover, **toute** fin d'une session de commande met
`LinkLost` en file avant d'écrire le `Goodbye`, y compris lors d'une panique du thread
(`SessionGuard`, garde RAII). La fin d'une session vidéo rend la caméra.

### 9.2 Coexistence avec Freenove

Une session de commande **authentifiée** suspend le protocole Freenove (ports 5000 et 8000) :
`Stop`, fermeture des clients Freenove, nouvelles connexions refusées. Après la fin de la
session, Freenove reste fermé pendant `remote.resume_delay` (30 s), le temps pour le navigateur
de se reconnecter. Une poignée de main ratée ne change rien. Détails : ADR 0015 § 7,
`protocole-freenove.md`.

### 9.3 Reconnexion du client

Politique de la page (`ReconnectPolicy`, ADR 0015 note 45) :

| Fin vue par la page | Action |
|---|---|
| Session jamais ouverte avec cette clé (mauvaise clé, certificat, rover injoignable) | Redemander la clé ; aucun nouvel essai automatique |
| Perte de lien d'une session ouverte | Nouvel essai après 1 s, délai doublé jusqu'à 10 s ; `takeover` seulement pendant `link_timeout` + 1 s (le rover peut encore tenir l'ancienne session, son « fantôme ») |
| `LinkTimeout`, `ProtocolError`, `Shutdown` | Nouvel essai, **sans** `takeover` (le rover a fermé sa session) |
| `Busy`, `Replaced` | Bouton « Prendre la main » (`takeover` explicite) |
| `UnsupportedVersion` | Aucun essai |
| `ClientRequest`, fermeture par la page | Rien |

## 10. Session vidéo

- Ouverte **après** la session de commande, avec `takeover` (le pilote reprend la vidéo à un
  autre spectateur). Une seule session vidéo à la fois.
- Messages permis : client → rover `Ping` et `Goodbye` ; rover → client `Video`, `Pong` (état
  toujours `Other`) et `Goodbye`. Tout autre message est une erreur (`WrongChannel`).
- La caméra démarre à l'ouverture et s'arrête à la fermeture ; elle est partagée avec le
  serveur vidéo Freenove (compteur d'utilisateurs, `SharedCamera`). Sans caméra configurée, la
  session est refusée en trame 1 par `Goodbye(Shutdown)` et la page n'insiste pas ; si la caméra
  refuse de démarrer, le rover envoie `Welcome` puis `Goodbye(Shutdown)`, et la page réessaie
  toutes les 2 s tant que la commande est ouverte.
- La session ferme après `link_timeout` sans `Ping` : un client figé ne garde pas la caméra
  allumée.

`VideoChunk` :

| Champ | Type | Sens |
|---|---|---|
| `frame` | `u32` | Numéro d'image, croissant |
| `index` | `u16` | Rang du morceau, à partir de 0 |
| `count` | `u16` | Nombre de morceaux de l'image |
| `data` | octets | Au plus 60 Kio |

- Une image JPEG (au plus 4 Mio) est découpée en morceaux de 60 Kio au plus, pour tenir dans un
  message Noise.
- **Pas de file d'attente** : la dernière image de la caméra est envoyée si elle est nouvelle ;
  une image est sautée si la précédente n'est pas partie. Débit borné par
  `trp.max_frame_rate` (15 images/s), cadence tenue sur l'échéance précédente.
- Le récepteur ne garde que l'image en cours : un morceau d'une image plus récente abandonne
  l'ancienne. La page n'affiche que la dernière image complète.

## 11. Compatibilité et évolution

- Version actuelle : **1** (`PROTOCOL_VERSION`), négociée par `Hello.versions` → `Welcome.version`.
- Les variantes d'`enum` ne sont qu'**ajoutées en fin**, jamais réordonnées ni retirées : les
  indices du § 6 restent valables. Un pair ancien ne sait pas décoder une variante nouvelle
  (postcard n'est pas autodescriptif) : une variante nouvelle n'est **émise** que si la version
  négociée la connaît.
- Les champs des structures ne changent jamais : tout ajout, retrait ou réordonnancement est une
  nouvelle version.

## 12. Limites connues

- **Clé unique** : un appareil perdu impose de changer la clé de tous ; quiconque la connaît a
  tous les droits.
- **Certificat** : sans l'autorité `mkcert` installée sur l'appareil, le navigateur avertit ;
  passer l'avertissement fait perdre la garantie d'intégrité de la page (la clé saisie pourrait
  être volée par une page altérée).
- **Fenêtre résiduelle au réveil d'une page figée** : le rover compte l'homme mort depuis la
  réception, la page depuis l'envoi ; une répétition retardée par le réseau peut croiser l'arrêt
  et relancer brièvement le rover (0,3 s au plus, ADR 0015 note 50).
- **Thread de session bloqué sans panique** : le lien ne borne plus un mode autonome ; seul le
  `command_timeout` du cœur (5 s) borne la conduite manuelle.
- **Serveur HTTPS séquentiel** : un client lent retarde le chargement de la page pour les autres
  (au plus `handshake_timeout`).
- Hors session TRP, le protocole Freenove reste **non authentifié** : le désactiver
  (`remote.enabled = false`) quand le navigateur suffit.
- Non mesuré sur le matériel : charge du Zero 2 W (TLS + Noise + vidéo).

## 13. Tests

| Niveau | Où |
|---|---|
| Types, encodage, session Noise, découpage vidéo | `terrarover-trp` `#[cfg(test)]` |
| HTTP, poignée de main, attente après échec | `terrarover-remote` `web` `#[cfg(test)]`, `tests/web_server.rs` |
| Logique des sessions (horloge simulée, file factice) | `terrarover-remote` `trp::control` `#[cfg(test)]` |
| Sessions de bout en bout (TLS réel, le test joue le rover) | `crates/terrarover-remote/tests/trp_sessions.rs` |
| Règles du client (horloge fournie) | `terrarover-pilot-web` `#[cfg(test)]` |
| Client TRP brut contre le runtime simulé | `crates/terrarover/tests/runtime_trp.rs` |
| Logique de la page contre le runtime simulé | `crates/terrarover/tests/pilot_client.rs` (ADR 0015 notes 51 et 52) |
