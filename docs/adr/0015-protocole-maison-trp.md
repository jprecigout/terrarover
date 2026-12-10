# ADR 0015 — Protocole maison TRP (TerraRover Protocol) pour un client navigateur

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07 ; options tranchées dans
  « Décisions de l'utilisateur »)
- **Date** : 2026-12-07
- **Décideurs** : software-architect, utilisateur
- **Complète** : ADR 0009 (« un protocole maison sera un second adaptateur »), ADR 0014
  (détection de perte de lien, risque résiduel)
- **S'appuie sur** : ADR 0016 (corrélation des commandes dans le cœur)

## Contexte

L'ADR 0009 a retenu le protocole TCP Freenove pour disposer tout de suite d'un client, en
consignant ses limites :

| # | Limite relevée (ADR 0009, ADR 0014) | Effet |
|---|---|---|
| L1 | Aucune authentification | Quiconque sur le réseau local pilote le rover |
| L2 | Aucune intégrité ni confidentialité | Un ordre peut être injecté ou modifié en transit (usurpation ARP sur le Wi-Fi) ; télémétrie et vidéo lisibles |
| L3 | Aucun heartbeat | Lien à demi ouvert détecté en ≈ 5 s (keepalive TCP), jusqu'à 75 s hors Linux |
| L4 | Aucun acquittement | Le client ne sait pas si `Stop`, un changement de mode ou un arrêt d'urgence a été pris en compte |
| L5 | Client muet pendant l'appui d'une touche | `command_timeout` relevé à 5 s : une touche maintenue après une perte de lien roule jusqu'à 5 s |
| L6 | Pas de versionnement | Toute évolution casse le client |
| L7 | Commandes du cœur inaccessibles | `EmergencyStop`, `Resume`, `SetMode(Manual)` explicite, `Drive(Arcade)` |
| L8 | Vidéo (port 8000) en clair, sans authentification | Quiconque sur le réseau voit la caméra |

Contraintes :

- le client Freenove reste utilisable (décision de l'utilisateur) ;
- threads synchrones, pas de runtime async (ADR 0003) ;
- ne pas inventer de cryptographie : n'assembler que des constructions éprouvées ;
- le cœur n'est modifié que pour la corrélation des acquittements (ADR 0016).

### Décisions de l'utilisateur (2026-12-07)

| # | Question | Réponse |
|---|---|---|
| 1 | Client cible | **Navigateur** (PC et téléphone) |
| 2 | Clé partagée unique ou clé par client | **Une clé unique** (PSK) |
| 3 | Modifier le cœur pour un acquittement « accepté par la machine d'états » | **Oui** (ADR 0016) |
| 4 | Désactiver Freenove dès qu'un client TRP est connecté | **Oui** |
| 5 | Vidéo dans TRP | **Dès la version 1** |

## Décision

### 1. Vue d'ensemble

Le rover sert lui-même le client : une page web statique, avec un module WebAssembly qui
contient le code protocolaire en Rust. Tout passe par **un seul port HTTPS**.

```mermaid
flowchart LR
    subgraph NAV["Navigateur (PC ou téléphone)"]
        UI["Page pilote<br/>HTML + JS"] --- WASM["terrarover-trp (WASM)<br/>Noise + postcard"]
    end
    subgraph ROVER["Rover"]
        TLS["TLS (rustls)<br/>port 8443"]
        ST["Fichiers statiques<br/>(intégrés au binaire)"]
        CTL["trp::control<br/>session de commande"]
        VID["trp::video<br/>session vidéo"]
        ARB{{"RemoteArbiter"}}
    end
    FC["Client Freenove"] -->|"TCP 5000 / 8000"| FS["freenove::*"]

    UI -->|"GET /"| TLS --> ST
    WASM -->|"WSS /trp/control"| TLS --> CTL
    WASM -->|"WSS /trp/video"| TLS --> VID
    CTL --> ARB
    FS --> ARB
    ARB -->|"try_send(Request)"| CH["canal de commandes borné"]
    CH --> RT["thread control → Rover"]
    RT -->|"RoverEvent (diffusion)"| CTL
    RT -->|"RoverEvent (diffusion)"| FS
```

Nouveaux éléments :

| Élément | Rôle |
|---|---|
| Crate `terrarover-trp` | Types de fil, encodage postcard, session Noise, machine d'états de session ; **sans E/S**, compilé pour `aarch64` (serveur) et `wasm32` (navigateur) |
| `terrarover-remote::web` | Serveur HTTPS synchrone : TLS (`rustls`), analyse HTTP minimale (`httparse`), fichiers statiques, montée en WebSocket (`tungstenite`, mode bloquant), **poignée de main Noise et `Hello`** (délai 2 s), puis remise de la session établie au thread de session |
| `terrarover-remote::trp` | Sessions de commande et de vidéo établies, délais de lien, homme mort, relais d'événements |
| `terrarover-remote::arbiter` | `RemoteArbiter` : quel protocole a le droit de piloter (§ 7) ; caméra partagée dans `terrarover-remote::camera` (§ 8, note 12) |
| Crate `terrarover-pilot-web` | Client navigateur : glue `wasm-bindgen`, page HTML/CSS/JS, clavier, manette, joystick tactile |

### 2. Pourquoi HTTPS **et** Noise

Le navigateur impose ses règles :

- il ne parle pas TCP brut : le transport est **WebSocket** ;
- la page, son JavaScript et son WebAssembly viennent du rover. **Servis en HTTP, ils
  pourraient être remplacés en transit** par une page piégée qui volerait la clé saisie. Seul
  HTTPS garantit l'intégrité du code client ;
- l'API Gamepad (manette) n'est disponible que dans un contexte sécurisé (HTTPS) dans les
  navigateurs récents (à vérifier sur les navigateurs visés).

Le rôle de chaque couche :

| Couche | Apporte | Ne suffit pas seule parce que… |
|---|---|---|
| TLS (certificat du rover) | Intégrité de la page et du WASM, contexte sécurisé, chiffrement | N'authentifie pas le client ; ne protège plus rien si l'utilisateur accepte un avertissement de certificat |
| Noise `NNpsk0` (clé partagée) | Authentification **mutuelle** par la PSK, clés éphémères par session, anti-rejeu | Ne protège pas le code de la page qui la manipule |

Avec `NNpsk0`, le premier message (`→ psk, e`) peut être rejoué par un tiers : le rover
n'est sûr de parler au détenteur de la PSK qu'à la réception du **premier message de
transport** du client (le `Hello`), qu'un tiers sans PSK ne peut pas chiffrer. C'est pourquoi
une session n'est dite **authentifiée** qu'après un `Hello` déchiffré, et que rien (arbitre,
caméra) ne bouge avant.

Le double chiffrement coûte peu (ChaCha20 sur Cortex-A53 : bien au-delà du débit vidéo
visé, à mesurer sur le Zero 2 W).

**Certificat** : une autorité de certification locale créée avec `mkcert` sur le PC de
l'utilisateur, installée **une fois** sur chaque appareil client ; certificat serveur pour
`terrarover.local` et l'adresse IP du rover, copié sur le rover (`trp.web.cert_file`,
`trp.web.key_file`). Procédure dans `deploiement.md`. Sans cette autorité, le navigateur
affiche un avertissement ; le passer reste possible mais fait perdre la garantie d'intégrité
de la page (consigné en Conséquences).

### 3. Clé partagée (PSK)

- 32 octets aléatoires, générés par `terrarover keygen` (`getrandom`), affichés en base64
  (QR code : évolution possible).
- Sur le rover : fichier `trp.psk_file` (défaut `/etc/terrarover/trp.key`), jamais dans
  le TOML. TRP **refuse de démarrer** si le fichier est lisible par un autre que son
  propriétaire (mode plus large que `0600`).
- Dans le navigateur : saisie (collage) à la première connexion ; case « Se souvenir sur cet
  appareil » qui la garde dans `localStorage` (origine du rover seulement).
- Rotation : nouveau fichier, redémarrage du service, nouvelle saisie dans les navigateurs.
- Défense contre l'épuisement : une poignée de main à la fois, délai 2 s ; après un échec,
  attente croissante par adresse IP (1 s, doublée jusqu'à 30 s), journalisée en `warn`. La PSK
  de 256 bits rend la force brute impossible : ce délai protège le CPU.

### 4. Format sur le fil

```
message WebSocket binaire = message Noise (≤ 65 535 octets)
clair = postcard(Frame { seq: u32, body: Body })
```

- Poignée de main `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s` (crate `snow`, compatible `wasm32`) :
  deux messages (`→ psk, e` puis `← e, ee`), puis messages de transport.
- En `wasm32-unknown-unknown`, `getrandom` doit utiliser son backend JavaScript
  (`crypto.getRandomValues` : fonctionnalité `js` en 0.2, `wasm_js` en 0.3).
- Nonce Noise implicite : une trame modifiée, rejouée, supprimée ou réordonnée rompt le
  déchiffrement et **ferme la session** (→ `LinkLost` si elle pilotait).
- Types de fil (`terrarover_trp::wire`) **distincts** des types du cœur ; conversion à la
  frontière, valeurs hors plage **refusées**, jamais saturées.
- Versionnement : `Hello { versions }` → `Welcome { version }` ; sans version commune,
  `Goodbye(UnsupportedVersion)`. Les `enum` de fil ne reçoivent que des variantes ajoutées en
  fin, ce qui garde l'encodage des anciennes ; mais postcard n'étant pas autodescriptif, un pair
  ancien **ne sait pas décoder** une variante nouvelle et ferme la session : envoyer une
  variante nouvelle est donc une rupture pour lui, permise seulement quand la version négociée
  la connaît (l'émetteur se règle sur la version de la session). Toute autre rupture passe par
  une nouvelle version.

Messages de la session de commande :

| Sens | Messages |
|---|---|
| Navigateur → rover | `Hello`, `Drive { throttle, turn }` (millièmes, `-1000..=1000`), `Wheels { left, right }`, `Stop`, `SetMode`, `PointHead { pan, tilt }`, `SetBuzzer`, `SetLeds`, `EmergencyStop`, `Resume`, `Subscribe(topics)`, `Ping { t }`, `Goodbye` |
| Rover → navigateur | `Welcome`, `Ack { seq, Queued \| Refused(reason) }`, `Outcome { seq, Accepted \| Rejected(reason) }`, `Pong { t, state }`, `Event(StateChanged \| Telemetry \| SafetyTripped \| BatteryLow)`, `Goodbye(reason)` |

```mermaid
sequenceDiagram
    autonumber
    participant N as Navigateur (WASM)
    participant W as remote::web
    participant C as trp::control
    participant A as RemoteArbiter
    participant R as thread control

    N->>W: WSS /trp/control (TLS)
    N->>W: Noise (psk, e)
    W->>N: Noise (e, ee)
    N->>W: Hello { versions 1..=1 }
    Note over W: session authentifiée (Hello déchiffré)
    W->>C: session établie (canal borné)
    C->>A: trp_connected()
    A->>A: Stop, Freenove suspendu (fermeture des clients)
    C->>N: Welcome { version 1, ping 200 ms, link_timeout 1 s, drive_refresh 300 ms }
    loop toutes les 100 ms pendant la conduite
        N->>C: Drive { throttle, turn }
        C->>R: try_send(Request anonyme)
    end
    loop toutes les 200 ms
        N->>C: Ping { t }
        C->>N: Pong { t, state }
    end
    N->>C: SetMode(LineFollowing), seq 7
    C->>R: try_send(Request { id, SetMode })
    C->>N: Ack { seq 7, Queued }
    R-->>C: RoverEvent::CommandOutcome { id, Err(HeadBusy…) } (ADR 0016)
    C->>N: Outcome { seq 7, Rejected(…) }
```

### 5. Heartbeat (L3) et homme mort (L5)

Les délais sont **portés par l'adaptateur** : `rover.safety.require_heartbeat` reste à `false`
(il couperait le client Freenove quand celui-ci est actif).

| Mécanisme | Défaut | Déclencheur | Effet |
|---|---|---|---|
| Heartbeat navigateur | `Ping` toutes les 200 ms | — | Toute trame valide repousse l'échéance de lien |
| Délai de lien (`trp.link_timeout`) | **1 s** | Aucune trame valide pendant 1 s | `LinkLost`, fermeture |
| Homme mort (`trp.drive_refresh`) | **300 ms** | Dernier ordre = conduite non nulle, non répété depuis 300 ms | `Stop` (réessayé) ; la session reste ouverte |
| Onglet masqué | — | Événement `visibilitychange` (page cachée) | Le client envoie `Stop` et cesse d'émettre |

- Le navigateur **répète** l'ordre de conduite à 10 Hz tant que la commande est tenue : une page
  figée arrête le rover en 300 ms.
- Un onglet en arrière-plan voit ses minuteries ralenties (≥ 1 s) : le heartbeat cesse, le
  rover s'arrête. C'est voulu (sûreté par défaut).
- Le navigateur surveille les `Pong` : sans réponse pendant 1 s, il affiche « lien perdu »,
  cesse d'émettre et tente une reconnexion.
- Chaque session établie est tenue par une **garde RAII** (`SessionGuard`) qui envoie
  `LinkLost` dans son `Drop`, y compris lors d'une panique du thread de session ; l'envoi est
  réessayé tant que la file est pleine, abandonné si la boucle de contrôle a disparu ou après
  le délai de lien (note 23), pour qu'un `Drop` ne bloque jamais :
  un thread de session mort ne laisse pas un mode autonome lancé par TRP sans borne de lien.
- Les couches 1 et 2 de l'ADR 0007 et le keepalive TCP de l'ADR 0014 restent actifs sur la
  connexion : filets de sécurité.

### 6. Acquittements (L4)

Deux niveaux, grâce à l'ADR 0016 :

1. `Ack { seq, Queued | Refused(reason) }` — immédiat, par l'adaptateur : ordre valide et
   déposé dans la file, ou refusé (`QueueFull`, `InvalidValue`, `Unsupported`) ; sur
   `QueueFull`, `Stop` et `EmergencyStop` ne sont pas refusés mais réessayés (ci-dessous).
2. `Outcome { seq, Accepted | Rejected(reason) }` — quand le thread de contrôle l'a traité :
   `Rover::handle_request` publie `RoverEvent::CommandOutcome { id, result }`.

- Concernés : `Stop`, `SetMode`, `EmergencyStop`, `Resume`, `PointHead`, `SetLeds`,
  `SetBuzzer`. Pour `SetLeds` et `SetBuzzer`, `Accepted` signifie « relayé à l'observateur
  des indicateurs », pas « appliqué » (ADR 0012).
- **Pas de réémission dans une session** : sur TCP + Noise, une trame ne peut pas se perdre
  sans que la session se ferme (§ 4). Le `seq` sert à corréler, pas à réémettre. Après une
  reconnexion, le navigateur relit l'état dans `Pong` et les événements, puis décide.
- `Stop`, `EmergencyStop` et `LinkLost` sont réessayés côté serveur tant que la file est
  pleine (comme l'ADR 0014).
- Ordres de conduite (`Drive`, `Wheels`) : flux remplacé à 10 Hz ; leur trame porte un `seq`
  mais ils sont remis au cœur **sans `RequestId`** (ADR 0016), donc ni `Ack` ni `Outcome`,
  sauf refus d'adaptateur. La télémétrie montre ce qui est appliqué.

### 7. Coexistence avec Freenove : `RemoteArbiter`

Un seul protocole pilote à la fois. Une session TRP **authentifiée** (après `Hello`) suspend
Freenove ; une poignée de main ratée ne change rien.

```mermaid
stateDiagram-v2
    [*] --> FreenoveOuvert
    FreenoveOuvert --> TrpActif : session TRP authentifiée
    TrpActif --> Reprise : fin de session (LinkLost)
    Reprise --> TrpActif : reconnexion TRP
    Reprise --> FreenoveOuvert : resume_delay écoulé (30 s)
```

- Entrée dans `TrpActif` : **`Stop` toujours envoyé** (réessayé), que Freenove ait piloté ou
  non, puis fermeture des clients Freenove 5000 et 8000.
- Pendant `TrpActif` et `Reprise`, les serveurs Freenove (5000 **et** 8000) acceptent puis
  ferment aussitôt toute connexion (journalisé).
- `Reprise` laisse au navigateur le temps de se reconnecter après une coupure Wi-Fi, sans qu'un
  client Freenove non authentifié ne prenne la main entre-temps.
- `remote.enabled = false` coupe Freenove définitivement.
- Une seule session de commande TRP à la fois. La poignée de main et le `Hello` ayant lieu
  dans `remote-web` (§ 9), une seconde session peut s'authentifier pendant que la première
  occupe `remote-trp-ctl` : sans `takeover`, `remote-web` lui répond `Goodbye(Busy)` ; avec
  `Hello { takeover: true }`, elle est déposée dans le canal de remise, et le thread de session,
  qui le consulte à chaque scrutation, envoie `Stop` puis ferme l'ancienne session avant de
  prendre la nouvelle.
- `RemoteArbiter` est une machine d'états (pattern **State**) partagée par les serveurs
  (`Arc`, injecté à la composition) ; ce n'est pas un bus d'événements (Mediator, écarté dans
  `design-patterns.md`).

### 8. Vidéo (L8) dès la version 1

- Connexion séparée `WSS /trp/video`, avec **sa propre** poignée de main Noise sur la même
  PSK. Séparée de la commande pour que la vidéo ne retarde jamais un `Ping` ou un `Stop`
  (blocage en tête de file sur une même connexion TCP).
- Une image JPEG (`Camera::latest_frame()`) est découpée en morceaux de 60 Kio au plus
  (limite d'un message Noise) : `VideoChunk { frame, index, count, data }`.
- **Pas de file d'attente** : si l'image précédente n'est pas encore partie, la nouvelle est
  sautée. `trp.max_frame_rate` borne le débit (défaut 15 i/s).
- La caméra démarre à l'ouverture de la session vidéo et s'arrête à sa fermeture, comme pour
  Freenove (`architecture.md` § 3.2 n° 7). Une seule session vidéo à la fois : une seconde
  session authentifiée reçoit `Goodbye(Busy)`, sauf avec `takeover`, qui remplace l'ancienne
  (même règle que la commande, § 7).
- La caméra est partagée par les deux serveurs vidéo : son démarrage et son arrêt passent par
  `RemoteArbiter`, qui **compte les utilisateurs** (arrêt au dernier ; mis en œuvre par
  `remote::camera::SharedCamera`, note 12). Sans cela, le serveur
  Freenove fermé par l'arbitre arrêterait la caméra que TRP vient de démarrer.
- Affichage : `Blob` → `createImageBitmap` → `<canvas>`.

### 9. Threads et événements

- Nouveau thread `remote-web` (acceptation, TLS, fichiers statiques, poignée de main Noise et
  `Hello` avec délai de 2 s), `remote-trp-ctl` et `remote-trp-video` (une session établie
  chacun, reçue de `remote-web` par un canal borné) : nombre fixe, sockets bloquants avec
  délais, comme l'ADR 0003. Les requêtes sont traitées séquentiellement, taille et délai
  bornés.
- Le canal de commandes transporte désormais des `Request` (ADR 0016).
- Les `RoverEvent` doivent atteindre deux adaptateurs. `Rover::subscribe` accepte déjà
  plusieurs observateurs : la racine de composition abonne **un `ChannelObserver` par
  adaptateur**, chacun avec son propre filtre. Celui de Freenove reste `Telemetry` et
  `BatteryLow` ; celui de TRP ajoute `StateChanged`, `SafetyTripped` et `CommandOutcome`
  (aujourd'hui, `ChannelObserver` filtre tout le reste, `architecture.md` § 3.3 n° 11).
  `try_send` : un événement est perdu si le canal est plein, comme aujourd'hui.

### 10. Configuration

```toml
[remote]                           # Freenove : section actuelle inchangée, plus resume_delay
enabled = true
# … réglages actuels (adresses, idle_timeout, keepalive_*, write_timeout, …)
resume_delay = "30s"               # Freenove fermé jusqu'à 30 s après la fin d'une session TRP

[trp]
enabled = true
psk_file = "/etc/terrarover/trp.key"   # mode 0600 exigé
link_timeout = "1s"
drive_refresh = "300ms"
handshake_timeout = "2s"
max_frame_rate = 15

[trp.web]
address = "0.0.0.0:8443"
cert_file = "/etc/terrarover/tls/cert.pem"
key_file = "/etc/terrarover/tls/key.pem"
max_request_bytes = 8192
```

Le TOML est lu avec `deny_unknown_fields` : garder `[remote]` à plat évite un désérialiseur sur
mesure pour un alias.

## Notes de mise en œuvre

### Étape 2 — crate `terrarover-trp` (2026-12-07)

| # | Décision | Code | Raison |
|---|---|---|---|
| 1 | `Frame { seq, body }` | `Frame<M> { seq, message }`, générique sur le sens (`ClientMessage`, `ServerMessage`) | Un seul type de trame, deux jeux de messages |
| 2 | `Hello { versions }` (+ `takeover`, § 7) | `Hello { versions, channel, takeover }`, `channel` = `Control` ou `Video` | La session vidéo a aussi besoin d'un `Hello` pour être authentifiée (§ 2) ; le rover sait ainsi à quel thread la remettre |
| 3 | `Outcome { seq, Accepted \| Rejected }` | `Outcome { seq, verdict }`, `Verdict::{Accepted, Rejected(Rejection)}` ; `Ack { seq, outcome: AckOutcome }` | Noms explicites. Variante `Other` (raisons, causes d'arrêt, états, déclencheurs) : émise par l'adaptateur pour une valeur du cœur sans équivalent dans la version négociée ; un pair ne reçoit jamais une variante qu'il ne connaît pas (§ 4) |
| 4 | `Subscribe(topics)` | `Subscribe { telemetry: bool }` | Seule la télémétrie est périodique ; états, déclencheurs de sûreté et résultats sont toujours envoyés |
| 5 | Télémétrie | État, batterie (mV), distance (`Unknown`, `NoEcho`, mm), capteurs de ligne, puissance gauche/droite ; **pas** les photorésistances | Ajoutées par une version ultérieure si le client en a besoin |
| 6 | Mauvaise clé détectée au `Hello` | Détectée **dès le premier message** : il porte une charge utile (vide) chiffrée avec la PSK | Comportement de `NNpsk0` ; un rejeu du premier message reste possible, l'authentification reste donc liée au `Hello` |
| 7 | `getrandom` avec backend JavaScript | Activé par le crate WebAssembly final (`terrarover-pilot-web`, étape 7), pas par `terrarover-trp` | Recommandation de `getrandom` pour les bibliothèques (ne pas casser les cibles WASM hors navigateur) |
| 8 | Compilation `wasm32` vérifiée en CI | Le dépôt n'a pas de CI ; graphe de dépendances vérifié (`cargo tree --target wasm32-unknown-unknown`), compilation à vérifier à l'étape 7 | La cible `wasm32-unknown-unknown` n'était pas installable dans l'environnement de développement |
| 9 | Typestate `Handshaking` → `Negotiating` → `Established` | Rover : `ServerHandshake` → `ServerAwaitingHello` → `Authenticated` → `ServerSession` ; navigateur : `ClientHandshake` → `ClientAwaitingWelcome` → `ClientSession` | L'étape `Authenticated` (clé prouvée, version commune) laisse l'appelant décider `Welcome` ou `Goodbye(Busy)` (§ 7) ; les types du rover sont `Send` (assertion de compilation), pour la remise de `remote-web` au thread de session |
| 10 | Numérotation croissante | Numérotation **sans trou** (1, 2, 3…) exigée en réception ; la session garde le canal du `Hello` et refuse les messages de l'autre canal (`WrongChannel`) ; le client refuse une version qu'il n'a pas proposée | Noise garantit déjà ordre et complétude : tout écart vient d'un pair défaillant ou hostile |
| 11 | (aucune : ajout hors ADR) | `Psk` sans `PartialEq`, effacée de la mémoire à sa destruction (`zeroize`) ; `snow` sans ses fonctionnalités par défaut (ni AES-GCM ni SHA-2) | Hygiène des secrets ; WebAssembly plus léger |

### Étape 3 — `RemoteArbiter` et caméra partagée (2026-12-07)

| # | Décision | Code | Raison |
|---|---|---|---|
| 12 | `RemoteArbiter` avec caméra à compteur (§ 8) | Deux modules : `remote::arbiter` (`RemoteArbiter`, pilote) et `remote::camera` (`SharedCamera`, `CameraUse` RAII) ; `VideoServer::bind` prend un `Arc<SharedCamera>` | Deux responsabilités distinctes ; la caméra n'a pas besoin du verrou de l'arbitre |
| 13 | « `Stop` toujours envoyé à l'entrée en `TrpActif` » | L'arbitre ne possède pas le canal de commandes : `enter_trp` change l'état, l'adaptateur TRP (étape 5) met ensuite son `Stop` en file. Les commandes Freenove sont mises en file **sous le verrou** de l'arbitre (`with_freenove`), donc avant ce `Stop` ou pas du tout | Ordre garanti sans donner le canal à l'arbitre |
| 14 | Fermeture des clients Freenove | Sans `LinkLost` : `Stop` et `LinkLost` Freenove passent aussi par l'arbitre et sont abandonnés pendant `TrpActive`/`Resuming` | Un `LinkLost` tardif freinerait le rover piloté au navigateur ; le `Stop` TRP suffit |
| 15 | `remote.freenove.resume_delay` | `remote.resume_delay` (section `[remote]` inchangée, § 10) | Cohérent avec la configuration retenue au § 10 |
| 16 | `enter_trp` / `leave_trp` | `enter_trp` rend un `TrpLease` (RAII) ; sa destruction remplace `leave_trp` (privé). Seule la session de **commande** prend un bail (pas la vidéo) ; elle met ensuite son `Stop` en file avec réessai | Une session qui panique ne peut pas laisser Freenove suspendu ; une session vidéo ne peut pas rouvrir Freenove pendant que la commande pilote. Chaque bail porte un numéro : seule la destruction du bail **courant** lance le délai, donc l'ancienne session d'un `takeover`, fermée après la nouvelle, ne rouvre pas Freenove |

### Étape 4 — serveur HTTPS/WebSocket `remote::web` (2026-12-07)

| # | Décision | Code | Raison |
|---|---|---|---|
| 17 | `rustls`, fournisseur `ring` | `rustls::crypto::ring::default_provider`, **déprécié** par rustls 0.23.48 (pas d'échange de clés post-quantique) ; dépréciation acceptée explicitement (`#[expect(deprecated)]`) | `aws-lc-rs`, qui l'offre, exige CMake pour la compilation croisée (ADR 0006) ; la couche Noise n'est pas post-quantique non plus. À revoir si la chaîne `cross` accepte `aws-lc-rs` |
| 18 | Remise de la session à son thread | `SessionQueue` / `SessionInbox` par canal (capacité 1) ; la garde RAII `Occupied`, **compteur** de sessions vivantes, est créée à la remise et portée par `NewSession` ; `Busy` si une session vit sans `takeover` ou si une session attend déjà ; `Goodbye(Shutdown)` s'il n'y a plus de thread de session | Le `Welcome` reste au thread de session (`Authenticated::welcome`) ; ni l'attente dans la file ni un `takeover` (ancienne et nouvelle sessions vivantes) ne laissent passer une session sans `takeover` ; aucune file ne grossit |
| 19 | — (ajout hors ADR) | `Origin` exigé et égal à `https://<Host>` pour la montée en WebSocket (403 sinon) ; chemin et canal du `Hello` doivent concorder (`Goodbye(ProtocolError)`) | Un autre site ouvert dans le navigateur ne peut pas ouvrir de session (détournement de WebSocket inter-sites) ; la PSK reste exigée |
| 20 | Attente par adresse après un échec | Comptée sur **tout échec après la montée en WebSocket** (mauvaise clé, message altéré, silence, message non binaire), pas sur un échec TLS ou HTTP ; adresse IPv6 comptée par préfixe /64 ; une adresse en attente est fermée avant TLS ; 256 entrées au plus | Un vrai navigateur n'échoue jamais à ce stade ; un navigateur qui sonde le certificat ne se bloque pas lui-même ; une rotation d'adresses IPv6 ne contourne pas l'attente ; mémoire bornée |
| 21 | Configuration `[trp.web]` | Non encore lue : `WebServer` est une bibliothèque testée seule ; le branchement dans le runtime (clé, certificat, `[trp]`) se fait à l'étape 6 | Sans thread de session (étape 5), une session remise ne serait servie par personne |
| 22 | Délai de poignée de main de 2 s (§ 3) | Délai **global** par connexion via `DeadlineStream` (`remote::net`) : chaque lecture et écriture réarme le délai du socket avec le temps restant. Le socket remis au thread de session garde cette échéance ; le thread de session la retire (`set_deadline(None)`) et pose ses propres délais | Un délai par appel système ne suffit pas : `rustls` lit jusqu'à recevoir un enregistrement complet, un client qui envoie un octet à chaque fois tiendrait le thread des heures (slowloris) |

### Étape 5 — sessions TRP `remote::trp` (2026-12-10)

| # | Décision | Code | Raison |
|---|---|---|---|
| 23 | `LinkLost` sur perte de lien (§ 5) | `SessionGuard` met `LinkLost` en file à **toute** fin de session de commande (délai de lien, `Goodbye` du client, remplacement, arrêt, panique), **avant** d'écrire le `Goodbye` (qui peut attendre `write_timeout` face à un pair mort) ; lors d'un `takeover`, `LinkLost` de l'ancienne session puis `Stop` de la nouvelle. Réessai tant que la file est pleine, quel que soit le drapeau d'arrêt, borné au délai de lien (1 s) ; le `Stop` d'ouverture et les arrêts du client ont la même borne ; si le `Stop` d'ouverture n'a pas pu être mis en file, la session est refusée (`Goodbye(Shutdown)`), la garantie d'ordre du § 7 n'étant plus tenue | Une seule règle, toujours sûre : le rover s'arrête et revient à `Idle` ; le nouveau pilote repart de là. Au-delà de 1 s de file pleine, la boucle de contrôle est bloquée et le chien de garde du cœur (ADR 0011) prend le relais ; le thread de session reste libre de lire son socket |
| 24 | `Pong { t, state }` | État suivi depuis les événements (`StateChanged`, télémétrie) : `Other` tant qu'aucun n'est arrivé ; la session vidéo répond toujours `Other` | Le thread de session ne lit pas l'état du rover (il appartient au thread `control`) |
| 25 | Ordres de conduite refusés (§ 6, « sauf refus d'adaptateur ») | File pleine : ordre de conduite abandonné et journalisé, **sans** `Ack` ; valeurs hors plage déjà refusées au décodage (fin de session) | Un `Ack` d'échec à 10 Hz n'apporte rien : l'ordre suivant le remplace |
| 26 | — | Au plus 64 ordres en attente de résultat ; au-delà, le plus ancien est oublié (son `Outcome` ne viendra pas, la page affiche l'ordre sans résultat, ADR 0016 note 5) | Mémoire bornée |
| 27 | Délais du § 5 | `TrpSessionConfig` : `Timing` annoncé (200 ms, 1 s, 300 ms), lecture du socket toutes les 20 ms (`poll_interval`), écriture bornée à 1 s (au-delà : lien perdu) ; minuteries sur l'horloge `Clock` injectée | La boucle unique d'un thread de session voit le socket, les événements, les minuteries, l'arrêt et le remplacement au moins toutes les 20 ms |
| 28 | — | La logique de session (`ControlLogic`) est séparée des E/S : sans socket ni thread, elle reçoit une trame, un événement ou l'heure et rend les messages à envoyer ; elle dépose les requêtes par le port interne `Submit` (file de commandes réelle, factice en test) et tire leurs identifiants de l'allocateur partagé | Testée sans réseau ni thread |
| 29 | Homme mort : « dernier ordre = conduite non nulle » (§ 5) | Armé par un ordre de conduite non nul ; désarmé seulement par un relâchement (conduite nulle) **mis en file**, ou par un ordre **mis en file** qui met fin à la conduite manuelle : `Stop`, arrêt d'urgence, `SetMode` d'un mode autonome. Klaxon, LED, tête, `Resume` et `SetMode(Manual)` le laissent armé (le cœur garde l'ordre de conduite en cours). Un ordre refusé (file pleine) le laisse armé | Le relâchement n'est envoyé qu'une fois : perdu, il laisserait le rover rouler jusqu'au `command_timeout` du cœur (5 s) ; une page figée après un coup de klaxon doit toujours arrêter le rover en 300 ms ; un mode autonome choisi juste après une conduite ne doit pas être annulé |
| 30 | Session vidéo (§ 8) | Le client **doit** aussi envoyer `Ping` sur la session vidéo : elle ferme sur `LinkTimeout` après 1 s de silence, comme la commande (et rend la caméra). Cadence des images tenue sur l'échéance précédente (pas de dérive due à la lecture toutes les 20 ms). Un `takeover` vidéo rend la caméra puis la reprend (redémarrage de `rpicam-vid`) | Exigence pour le client de l'étape 7 ; un client figé ne garde pas la caméra allumée |

### Étape 6 — branchement dans le runtime (2026-12-10)

| # | Décision | Code | Raison |
|---|---|---|---|
| 31 | `[trp] enabled = true` (§ 10) | **Désactivé par défaut** ; activation après préparation de la clé et du certificat (`deploiement.md` § 2 bis) | Activé sans clé ni certificat, le service refuserait de démarrer après une installation neuve |
| 32 | Clé : mode plus large que `0600` refusé (§ 3) | Même règle pour la **clé privée TLS** (`trp.web.key_file`) ; refus aussi si le dossier est modifiable par d'autres comptes ; chaque fichier ouvert une fois, contrôlé sur ce descripteur et lu depuis lui dans une mémoire effacée après usage ; contrôle fait en tête de `Runtime::start`, avant tout thread ; message avec la commande à lancer (`chmod 600`, `chmod go-w`). Le propriétaire n'est pas contrôlé (le compte `terrarover` doit l'être ; un fichier d'un autre compte en 600 lui est de toute façon illisible) | La clé privée TLS est un secret au même titre que la PSK ; pas de course entre contrôle et lecture ; la clé lue ne traîne pas en mémoire |
| 33 | `terrarover keygen` (§ 3) | `terrarover keygen` affiche la clé ; `--output PATH` l'écrit dans un fichier temporaire **créé** en mode 600 dans le même dossier, synchronisé sur le disque, puis mis en place d'un seul coup : lien sans écrasement (refusé si le fichier existe), ou renommage avec `--force` ; le propriétaire est ensuite donné au compte du service (`chown`) | Jamais de fenêtre où la clé serait lisible par un autre compte, même par un descripteur ouvert sur un ancien fichier trop ouvert ; jamais de clé à moitié écrite ; pas d'écrasement accidentel d'une clé en service |
| 34 | Délais du § 5 | Configurables (`ping_period`, `link_timeout`, `drive_refresh`), bornés à 65 535 ms (annoncés en millisecondes sur 16 bits) ; `ping_period` au plus la moitié de `link_timeout` | Un seul `Ping` en retard ne doit pas fermer la session |
| 35 | — | Sans caméra, `remote-trp-video` n'est pas lancé : les sessions vidéo reçoivent `Goodbye(Shutdown)` ; la page provisoire (`StaticSite::placeholder`) est servie jusqu'à l'étape 7 | Le client distingue « pas de vidéo » d'une erreur |
| 36 | Nom `terrarover.local` (§ 2) | `docs/deploiement.md` utilise `rover.local`, le nom du Pi dans tout ce document ; le certificat doit porter le nom et l'adresse IP tapés dans l'URL | Exemple de l'ADR ; le nom réel est celui donné au Pi |
| 37 | — | `handshake_timeout` borné à 30 s et `max_request_bytes` à 64 Kio ; à l'arrêt, tous les serveurs (Freenove et TRP) sont prévenus avant d'être joints | Une connexion à la fois : un délai long laisserait un client lent tenir le serveur ; les dernières écritures (un `Goodbye` à un pair mort) se chevauchent au lieu de s'additionner face au délai d'arrêt de systemd (5 s) |

### Étape 7 — client navigateur `terrarover-pilot-web` (2026-12-10)

| # | Décision | Code | Raison |
|---|---|---|---|
| 38 | Crate `terrarover-pilot-web` : glue `wasm-bindgen`, page HTML/CSS/JS (§ 1) | Le Rust porte les règles du protocole et de sûreté du client : sessions (`Connection`, pattern State sur les typestates de `terrarover_trp::session`), heartbeat et chien de garde (`Heartbeat`), répétition et limitation de la conduite, étiquetage des `Ack`/`Outcome`, réassemblage vidéo (`ControlPilot`, `VideoPilot`), reconnexion et `takeover` (`ReconnectPolicy`). Le JavaScript (`www/app.js`) porte le navigateur : WebSockets, minuteries, clavier, manette, joystick (priorité et zone morte), canvas, ainsi que deux règles simples non testées automatiquement : la suspension quand la page est masquée (note 41) et la détection « pas de caméra » (note 46). Façade `ControlLink` / `VideoLink` / `Reconnect` : méthode appelée, puis `takeOutgoing()` vidé dans la WebSocket et `takeUpdates()` (JSON aux noms stables) affiché | Règles de sûreté écrites une fois, testées nativement (`cargo test`, horloge `Millis` fournie par l'appelant) ; la page ne voit ni clé, ni nonce, ni numéro de trame |
| 39 | `getrandom` en JavaScript (note 7) ; compilation `wasm32` (note 8) | Dépendance `getrandom` (`wasm_js`) déclarée pour `wasm32-unknown-unknown` seulement ; compilation, `clippy` et `wasm-bindgen` vérifiés pour cette cible. Profil `pilot-web` (`opt-level = "s"`, `panic = "abort"`, `strip = "debuginfo"`) | Le module ne peut pas dérouler une panique ; `wasm-bindgen` lit les sections que `strip = true` retirerait ; module d'environ 220 Kio |
| 40 | Pages intégrées par `include_bytes!` (Conséquences) | `scripts/build-pilot-web.sh` écrit `crates/terrarover-pilot-web/pkg/` (ignoré par git) ; `crates/terrarover/build.rs` pose la cfg `pilot_web` s'il est complet, sinon page provisoire et `warn` au démarrage ; `scripts/package.sh` construit la page avant `cross` et exige sa présence (`TERRAROVER_REQUIRE_PILOT_WEB=1`, transmis par `Cross.toml`) | `cargo build` et `cargo test` sans chaîne WebAssembly ; jamais d'archive avec la page provisoire ; l'outil `wasm-bindgen` doit avoir la version exacte de `Cargo.lock` (vérifiée par le script) |
| 41 | Onglet masqué : « envoie `Stop` et cesse d'émettre » (§ 5) | `Stop`, puis `Goodbye` sur les deux sessions et fermeture des WebSockets (`visibilitychange`, `pagehide`) ; reconnexion quand la page redevient visible, **sans** `takeover` (aucune session fantôme après un `Goodbye`) : si un autre appareil a pris le pilotage entre-temps, la page affiche « Occupé » | Même effet sur le rover (arrêt, `LinkLost`), sans attendre la seconde du délai de lien ; revenir sur l'onglet ne retire jamais le pilotage à un autre appareil sans action de l'utilisateur |
| 42 | Le navigateur surveille les `Pong` pendant 1 s (§ 5) | Échéance repoussée par **toute** trame valide du rover (`Pong`, télémétrie, acquittements), délai = `link_timeout` du `Welcome` ; ouverture (poignée de main jusqu'au `Welcome`) bornée à 5 s | Même règle que le rover (« toute trame valide repousse l'échéance ») ; le rover répond à chaque `Ping`, donc le silence signale un lien mort |
| 43 | Répétition à 10 Hz (§ 5) | Période = `drive_refresh / 3`, bornée à [20 ms, 100 ms] ; un ordre inchangé n'est envoyé que par la répétition ; un ordre **modifié** part au plus toutes les demi-périodes (50 ms), le dernier l'emportant, sauf le départ depuis le repos et le relâchement (`Drive` nul, envoyé une fois), jamais retardés | Deux répétitions de marge avant l'homme mort du rover ; un stick ou un doigt en mouvement continu ne remplit pas la file de commandes du rover (20 ordres par seconde au plus au lieu de 50) |
| 44 | — (ajout hors ADR) | « Commandes au repos d'abord » : après l'ouverture d'une session, un `Stop`, un arrêt d'urgence ou un `SetMode` autonome, et quand le rover quitte de lui-même la conduite manuelle (`StateChanged` vers un autre état que `Active(Manual)`, ou télémétrie `Halted`/`ShuttingDown` si ce changement d'état a été perdu), aucun ordre de conduite n'est envoyé avant un relâchement des commandes ; la manette est ignorée quand la fenêtre n'a pas le focus (état figé dans certains navigateurs), comme le clavier | Une touche restée enfoncée pendant une reconnexion, ou un stick resté poussé, ne relance pas le rover par surprise, quelle que soit l'origine de l'arrêt (un `Resume` après un arrêt de sûreté ne fait pas repartir le rover) ; précisée par la note 50 |
| 45 | Reconnexion (§ 5) | `ReconnectPolicy` (Rust, testée) : après une perte de lien d'une session qui pilotait, nouvel essai, délai 1 s doublé jusqu'à 10 s ; `takeover` **seulement** pendant la fenêtre où le rover peut encore tenir la session perdue (`link_timeout` + 1 s, et jamais après un `Goodbye` du rover : `LinkTimeout`, `ProtocolError`, `Shutdown` ferment sa session), ensuite `Busy` comme tout nouvel arrivant. Après un échec **sans** session ouverte avec cette clé : aucun nouvel essai, retour à la saisie de la clé. `Busy` ou `Replaced` : bouton « Prendre la main » (`takeover` explicite) | Réessayer une mauvaise clé ne ferait qu'allonger l'attente imposée par le rover (§ 3) ; le navigateur ne distingue pas mauvaise clé, certificat refusé et rover injoignable (le rover ferme sans répondre). Le `takeover` ne remplace que son propre fantôme : un appareil qui retrouve le réseau ne reprend pas en silence le rover à celui qui pilote désormais (§ 7) |
| 46 | Vidéo (§ 8, note 30) | Session vidéo ouverte **après** l'ouverture de la commande, avec `takeover` (le pilote reprend la vidéo à un autre spectateur) ; `Ping` comme la commande ; refus immédiat `Goodbye(Shutdown)` = pas de caméra, sans nouvel essai ; seule la dernière image reçue est décodée | Une clé fausse n'échoue qu'une fois ; un client figé ne garde pas la caméra ; même règle « pas de file » que le rover |
| 47 | Clé dans `localStorage` (§ 3) | Enregistrée seulement après une session ouverte avec elle ; validée en Rust (`isValidKey`) ; jamais journalisée ; champ vidé après la saisie ; `localStorage` indisponible = clé gardée pour la page seulement | Pas de clé fausse retenue ; navigation privée tolérée |
| 48 | Clavier, manette, joystick tactile | Clavier par `event.code` (touches physiques : ZQSD sur AZERTY = WASD sur QWERTY, flèches), Espace = `Stop`, Échap = arrêt d'urgence ; manette (API Gamepad, disposition standard) : stick gauche, B = `Stop`, Y = arrêt d'urgence ; joystick par Pointer Events (capture du pointeur) ; priorité tactile > manette > clavier ; « Puissance max » (20 à 100 %) | Une seule source à la fois ; arrêt d'urgence accessible depuis chaque moyen de pilotage |
| 49 | En-têtes de sécurité (note 19) | Page sans script ni style en ligne : la politique `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'` suffit ; vérifié de bout en bout dans Chrome sans interface contre `run --sim` (conduite au clavier et au joystick, mode, arrêt d'urgence et reprise, vidéo, appareil occupé, rover figé puis reconnexion) | Aucune exception à la politique de sécurité du contenu |

### Étape 8 — tests d'intégration client natif ↔ serveur (2026-12-10)

| # | Décision | Code | Raison |
|---|---|---|---|
| 50 | Précision de la note 44 (§ 5) : nouveau déclencheur, aucune règle nouvelle | **Conduite périmée** : un ordre tenu qui n'a pas été envoyé depuis plus que le `drive_refresh` annoncé (page figée) n'est plus répété ; le flux de conduite est désarmé, il faut relâcher les commandes. Vérifié avant tout envoi, dans `poll` comme dans `drive` (la page lit les commandes avant son minuteur) | Défaut trouvé par ces tests : au réveil d'une page figée plus de 0,3 s, la répétition partait **avant** l'arrivée du `StateChanged` de l'arrêt (l'événement suit l'arrêt des roues d'un cycle de contrôle et d'une scrutation de session) et relançait le rover. Le résultat dépendait d'une course de quelques dizaines de millisecondes. Reste une fenêtre étroite : le rover compte le délai depuis la **réception**, la page depuis l'**envoi** ; une répétition envoyée juste avant 300 ms mais retardée par le réseau peut arriver après l'arrêt et relancer le rover jusqu'au `StateChanged` (désarmement), puis l'homme mort suivant : 0,3 s au plus, comme une gigue réseau en conduite normale. Une marge (seuil plus court que `drive_refresh`) fermerait cette fenêtre mais arrêterait le rover sur des à-coups de la page de 0,2 à 0,3 s, qui ne l'arrêtent pas aujourd'hui ; exiger un relâchement côté rover changerait le protocole : non retenu sans décision de l'utilisateur |
| 51 | « Client natif » (plan, étape 8) | Pas de nouveau client : la logique de la page (`ControlPilot`, `VideoPilot`, `ReconnectPolicy` de `terrarover-pilot-web`, le code même compilé en WebAssembly) est exécutée nativement par `crates/terrarover/tests/pilot_client.rs`. `tests/common/native.rs` joue le rôle de `app.js` : socket TLS + WebSocket, minuteur de 20 ms, envoi après chaque appel, fin de session et nom de fin (`endName`) transmis à la politique de reconnexion. `terrarover-pilot-web` devient une dépendance **de test** du paquet `terrarover` | Teste ensemble les deux moitiés écrites séparément (sessions du rover, règles du client) sans navigateur ni chaîne WebAssembly ; un second client natif aurait ses propres défauts et ne prouverait rien sur la page. Coût : `cargo test -p terrarover` sans `sim` compile aussi `terrarover-pilot-web` (quelques secondes) |
| 52 | Scénarios | Runtime complet en simulation (`compose`, `[trp]` activé, certificat `rcgen`, clé en mode 600), vérifications sur les **moteurs simulés** plutôt que sur les trames ; délai de lien porté à 3 s quand il faut distinguer l'homme mort (0,3 s) ou une session fantôme de la fin du lien. Aide commune (`tests/common/mod.rs`) partagée avec `runtime_trp.rs` | Les tests portent sur les promesses de l'ADR (le rover s'arrête, ne repart pas par surprise, ne se laisse pas prendre sans « Prendre la main »), pas sur l'encodage, déjà couvert par `terrarover-trp` et `trp_sessions.rs` |

### Étape 9 — documentation (2026-12-10)

| # | Décision | Code | Raison |
|---|---|---|---|
| 53 | Documentation (plan, étape 9) | Les parties de l'étape 9 ont été écrites avec le code de chaque étape (règle « doc dans le même commit ») : `architecture.md` § 3, 3.3 n° 11, 7.2, 7.3, 10, 12 (tableau et exemple `[trp]`) et 13 ; table des threads de `runtime.rs` ; `config/terrarover.example.toml` (`[trp]`, `[trp.web]`, vérifié par un test) ; `design-patterns.md` (typestate de session, State de `RemoteArbiter`, RAII de `SessionGuard`) ; `deploiement.md` § 2 bis. Restaient : `protocole-trp.md` (référence du protocole tel que mis en œuvre, avec les indices postcard des variantes), la couche « 2 bis. Lien TRP » de l'arrêt sûr (§ 9), le § 12 (liste des sections, phrase périmée sur un « client maison ») et le § 14 (TRP n'est plus une évolution prévue), l'index `docs/README.md` et le `README.md` racine, les renvois des ADR 0007 et 0014 vers cet ADR, et une note de l'ADR 0016 (pas de délai d'`Outcome` dans la page). Les exemples d'encodage de `protocole-trp.md` sont vérifiés par un test de `terrarover-trp` (`codec`) | Un client tiers (ou une future version) doit pouvoir parler TRP sans lire le code ; postcard n'étant pas autodescriptif, l'indice de chaque variante fait partie du contrat |

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| HTTP + WebSocket + Noise (sans TLS) | Page et WASM remplaçables en transit : vol de la PSK ; manette indisponible hors HTTPS |
| HTTPS + WSS + mot de passe applicatif (sans Noise) | Mot de passe exposé si l'utilisateur passe un avertissement de certificat ; authentification à concevoir (défi-réponse, rejeu) |
| Certificats clients TLS (mTLS) | Installation d'un certificat client sur chaque téléphone, peu commode ; aucun bénéfice sur la PSK avec une clé unique |
| Certificat public (Let's Encrypt) | Exige un nom de domaine public et un défi DNS ; dépendance à Internet |
| Commande et vidéo sur une même connexion | La vidéo retarde les `Ping` et `Stop` (blocage en tête de file TCP) |
| WebRTC pour la vidéo | Pile énorme (DTLS, SRTP, ICE) ; hors de portée d'un serveur synchrone simple |
| Client JavaScript seul (sans WASM) | Code protocolaire écrit deux fois (Rust et JS), Noise en JS à choisir et auditer |
| Laisser Freenove actif en même temps (bail partagé) | Écarté par l'utilisateur : Freenove est suspendu dès qu'un client TRP est connecté |
| Clés Noise par client (`IK`/`KK`) | Écarté par l'utilisateur pour la version 1 : une clé unique |
| `require_heartbeat` global du cœur | Couperait le client Freenove quand il est actif |

## Conséquences

- ✅ **L1, L2, L8** : commande, télémétrie et vidéo réservées aux détenteurs de la PSK,
  chiffrées, intègres, non rejouables ; code client servi en HTTPS.
- ✅ **L3, L5** : risque résiduel en TRP ramené à **0,3 s** (page figée) et **1 s** (lien
  perdu), sans toucher au `command_timeout` de 5 s du client Freenove.
- ✅ **L4, L6, L7** : acquittements à deux niveaux, versions négociées, arrêt d'urgence et
  reprise accessibles.
- ✅ Freenove ne peut pas reprendre la main pendant une session TRP ni dans les 30 s qui
  suivent sa fin.
- ✅ Aucune installation sur le client : un navigateur suffit (PC, téléphone).
- ⚠️ **Hors session TRP, Freenove reste non authentifié** (ports 5000 et 8000) ; le désactiver
  (`remote.enabled = false`) quand le client navigateur suffit.
- ⚠️ **Clé unique** : un appareil perdu impose de changer la clé pour tous ; quiconque connaît
  la PSK a tous les droits.
- ⚠️ **Certificat** : l'autorité `mkcert` doit être installée sur chaque appareil ; sur iOS,
  il faut aussi l'activer dans les réglages. Sans elle, l'intégrité de la page n'est plus
  garantie.
- ⚠️ Chaîne de construction plus longue : cible `wasm32-unknown-unknown`, `wasm-bindgen`, pages
  intégrées au binaire par `include_bytes!` (`scripts/package.sh`).
- ⚠️ Nouvelles dépendances : `snow`, `postcard`, `rustls` (fournisseur `ring`, compilable par
  `cross`), `tungstenite`, `httparse`, `getrandom`, `wasm-bindgen`.
- ⚠️ `remote-web` traite poignées de main (2 s au plus) et fichiers statiques à la suite : un
  client lent retarde le chargement de la page pour les autres (acceptable pour un ou deux
  appareils).
- ⚠️ Charge CPU du Zero 2 W (TLS + Noise + vidéo) à mesurer ; `max_frame_rate` est le levier.
- ⚠️ Risque résiduel chiffré :

  | Situation | Borne |
  |---|---|
  | TRP, déconnexion franche | ≈ 0,1 s |
  | TRP, page figée ou onglet masqué, connexion vivante | 0,3 s (`drive_refresh`) ; au réveil, relâchement exigé (note 50 : fenêtre résiduelle de 0,3 s au plus si une répétition tardive croise l'arrêt) |
  | TRP, lien à demi ouvert (Wi-Fi coupé) | 1 s (`link_timeout`) |
  | TRP, trame altérée ou rejouée | ≈ 0,1 s (session fermée → `LinkLost`) |
  | TRP, thread de session mort (panique) | ≈ 0,1 s (`LinkLost` envoyé par le `Drop` de la garde) |
  | TRP, thread de session bloqué sans panique | non borné par le lien en mode autonome ; mode manuel borné par `command_timeout` (5 s) |
  | Freenove (inchangé, hors session TRP) | 5 s (`command_timeout`, ADR 0014) |

## Plan de mise en œuvre

1. ADR 0016 : `Request`, `RequestId`, `Rover::handle_request`, `RoverEvent::CommandOutcome` ;
   canal de commandes en `Request` ; un `ChannelObserver` filtré par adaptateur.
2. Crate `terrarover-trp` : types de fil, postcard, session Noise, machine d'états de session
   (typestate `Handshaking` → `Negotiating` → `Established`) ; tests purs, compilation `wasm32`
   vérifiée en CI.
3. `remote::arbiter` (`RemoteArbiter` : états, caméra à compteur) et branchement dans les
   serveurs Freenove.
4. `remote::web` : TLS, HTTP minimal, fichiers statiques, montée en WebSocket, poignée de main
   Noise et `Hello`, canal de remise des sessions.
5. `remote::trp` : session de commande (délais de lien et homme mort sur `Clock` simulée,
   acquittements, garde RAII, `takeover`), puis session vidéo.
6. `terrarover keygen`, vérification des permissions, configuration, procédure `mkcert`.
7. `terrarover-pilot-web` : page pilote (clavier, manette, joystick tactile, vidéo, état,
   arrêt d'urgence toujours visible) — fait (notes 38 à 49, précisées par la note 50).
8. Tests d'intégration client natif ↔ serveur avec le rover simulé (`terrarover-sim`) — fait
   (notes 50 à 52).
9. Documentation — fait (note 53) : `architecture.md` (§ 3, dont § 3.3 n° 11, § 7.2, § 9,
   § 10, § 12, § 14), `config/terrarover.example.toml` (sections `[trp]` et `[trp.web]`, vérifié par un test),
   table des threads de `runtime.rs`, `design-patterns.md` (typestate de session, State pour
   `RemoteArbiter`, RAII pour `SessionGuard`), nouveau `protocole-trp.md`,
   `deploiement.md` (certificat, clé).
