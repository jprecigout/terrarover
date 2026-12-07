# ADR 0005 — Caméra : processus enfant `rpicam-vid` plutôt que liaison libcamera

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

La caméra CSI est pilotée par libcamera (Raspberry Pi OS Bookworm ; côté Python, Freenove
utilise `picamera2`). Le besoin immédiat est un flux vidéo 400 × 300 vers le client Freenove
(images JPEG préfixées par leur longueur). Le besoin futur est un traitement d'image léger
(suivi de ligne par caméra). Sur le Zero 2 W (512 Mo), la mémoire et le CPU sont rares, et une
défaillance de la pile caméra ne doit jamais affecter la boucle de contrôle.

## Décision

- L'adaptateur `RpicamCamera` (port `Camera`) lance **`rpicam-vid` en processus enfant** :
  `--codec mjpeg`, 400 × 300, 15 fps, sortie sur stdout (`-o -`), sans prévisualisation, durée
  infinie, options de retournement selon la configuration.
- Un thread `camera-reader` découpe le flux par marqueurs JPEG (`FFD8` … `FFD9`) et remplace
  l'unique emplacement « dernière image » (`Mutex<Option<Frame>>`, données en `Arc<[u8]>`).
- **Arrêt propre** (`Camera::stop` et `Drop`, décision utilisateur du 2026-12-07) :
  1. SIGTERM au processus via `rustix::process::kill_process` (API sûre : aucun `unsafe` dans
     notre code, `#![forbid(unsafe_code)]` conservé), pour que `rpicam-vid` libère la caméra et
     ferme proprement la pile libcamera ;
  2. attente bornée par `Child::try_wait` (`stop_grace`, 500 ms par défaut, configurable) ;
  3. si le processus vit encore : `Child::kill` (SIGKILL) puis `Child::wait` (pas de zombie).
  Le `Drop` ne panique jamais ; les erreurs sont journalisées.
- Fin inattendue du processus : `latest_frame()` renvoie `None`, un événement est journalisé,
  redémarrage avec temporisation croissante ; la boucle de contrôle n'est pas concernée.
- Pour la vision future : `PixelFormat::Yuv420` (`--codec yuv420`) à basse résolution, plan Y
  utilisé directement. Le streaming simultané sera réexaminé dans un nouvel ADR.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Liaison Rust à libcamera (`libcamera-rs`) | Liaison jeune, dépend des en-têtes C++ libcamera de la cible : compilation croisée nettement plus complexe ; une erreur de la pile caméra se propage dans notre processus. |
| GStreamer (`gstreamer-rs` + `libcamerasrc`) | Lourd en mémoire et en dépendances pour un Zero 2 W ; compilation croisée complexe. |
| V4L2 direct | Sur Bookworm, les capteurs CSI passent par libcamera (pipeline ISP) ; l'accès V4L2 brut ne fournit pas d'image exploitable sans réimplémenter l'ISP. |
| Encodage JPEG en Rust depuis du YUV | Coût CPU sur A53 alors que le VideoCore encode le MJPEG (encodeur matériel des Pi ≤ 4, à confirmer sur Zero 2 W). |
| Arrêt par `Child::kill` seul (SIGKILL immédiat) | `rpicam-vid` ne peut pas libérer la caméra proprement ; risque de capteur occupé au redémarrage suivant. |
| Envoyer SIGTERM via `libc::kill` | Exige un bloc `unsafe` (FFI) ; `rustix` offre la même opération en API sûre. |
| `nix` pour les signaux | Équivalent fonctionnel ; `rustix` est plus léger et déjà présent dans l'arbre de dépendances de nombreux crates. |
| Garder un service Python `picamera2` séparé | Deux langages et deux environnements à maintenir ; RAM Python significative sur 512 Mo. |

## Conséquences

- ✅ Isolation : plantage ou fuite mémoire de la pile caméra confinés dans un processus jetable.
- ✅ Aucune dépendance native à la compilation : le binaire se compile en croisé sans libcamera.
- ✅ Mémoire bornée côté Rust : au plus deux images vivantes (≈ 15–30 Ko chacune).
- ⚠️ Dépendance à l'exécution : paquet `rpicam-apps` (ou `rpicam-apps-lite`) installé sur la
  cible, nom de commande `rpicam-vid` (ancien nom `libcamera-vid`) — chemin de l'exécutable
  configurable, présence vérifiée au démarrage.
- ⚠️ Nouvelle dépendance `rustix` dans `terrarover-hardware` (feature `process` uniquement).
- ⚠️ L'arrêt de la caméra peut prendre jusqu'à `stop_grace` : il se fait dans le thread principal,
  après l'arrêt des moteurs, jamais dans la boucle de contrôle.
- ⚠️ Pas de contrôle fin à la volée (exposition, résolution) sans relancer le processus.
- ⚠️ Empreinte mémoire de `rpicam-vid` et réglage CMA du Zero 2 W à mesurer sur cible.
