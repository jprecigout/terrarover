# ADR 0003 — Modèle de concurrence : threads synchrones, pas de runtime async

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

Le rover doit exécuter une boucle de contrôle régulière (20 Hz), surveiller cette boucle,
servir un client TCP de commandes, diffuser la vidéo et lire la sortie de la caméra. La cible la
plus contrainte est le Zero 2 W : 512 Mo de RAM (dont une part réservée au GPU/CMA), 4 cœurs
Cortex-A53. Les accès matériels (`i2c-dev`, `spidev`, `gpiocdev`) sont des appels système
bloquants ; il n'existe pas de pilote asynchrone natif pour eux sous Linux. Le nombre de sources
d'E/S est petit et fixe (1 client de commandes, 1 client vidéo).

## Décision

- Modèle **synchrone à threads `std`** en nombre fixe : `main`, `control`, `supervisor`,
  `remote-cmd`, `remote-video`, `camera-reader` (+ le processus `rpicam-vid`).
- **Un seul propriétaire** du `Rover` : le thread `control`. Les autres threads communiquent par
  messages : `std::sync::mpsc::sync_channel` **bornés**, envois en `try_send` (personne ne bloque
  la boucle de contrôle).
- Partages restreints à : `Arc<Heartbeat>` et `Arc<TripFlag>` (atomiques, ADR 0011), `Arc<dyn EmergencyStop>`,
  `Arc<dyn Camera>`, `Arc<dyn Clock>`.
- Cadencement par échéances absolues (`next += period`) pour éviter la dérive ; un retard est
  journalisé et compté, jamais rattrapé en rafale.
- Sockets bloquants avec `set_read_timeout` pour permettre l'arrêt propre et l'envoi de la télémétrie ; la détection de la perte de lien est décrite par l'ADR 0014 (déconnexion, keepalive TCP, `idle_timeout`).

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| `tokio` (multi-thread ou `current_thread`) | Les E/S matérielles restent bloquantes (`spawn_blocking` partout) ; +binaire et +mémoire ; propagation de `async` dans les traits de ports (le cœur deviendrait dépendant d'un modèle d'exécution) ; aucun besoin de milliers de connexions. |
| `async` sans runtime lourd (`smol`, `embassy` sur Linux) | Mêmes problèmes de contamination des ports pour un bénéfice nul à ce volume d'E/S. |
| `Arc<Mutex<Rover>>` partagé entre threads | Verrou tenu pendant des E/S lentes (ultrason ≈ 20 ms), inversion de priorité, ordre des commandes non déterministe. |
| Tout dans un seul thread (boucle d'événements maison avec `poll`) | Une lecture caméra ou réseau lente retarderait la boucle de contrôle ; plus complexe à écrire que quelques threads. |
| `crossbeam-channel` | Les canaux `std` (réimplémentés sur crossbeam depuis Rust 1.67) suffisent ; une dépendance de moins. |

## Conséquences

- ✅ Les ports restent des traits synchrones simples, faciles à implémenter et à simuler.
- ✅ Empreinte mémoire faible et prévisible (piles de threads de 2 Mo virtuels, peu de pages
  réellement utilisées ; taille de pile réduite configurable pour les threads réseau).
- ✅ Raisonnement simple sur la sûreté : un seul thread écrit sur les actionneurs (hors arrêt
  d'urgence, volontairement indépendant).
- ⚠️ Un appel bloquant dans un port peut retarder le cycle : chaque adaptateur doit borner ses
  attentes (timeout ultrason, relectures ADC bornées) ; le watchdog (ADR 0007) couvre le reste.
- ⚠️ Si un futur besoin réseau devient important (plusieurs clients, WebSocket, HTTP), il sera
  isolé dans `terrarover-remote` (éventuellement async en interne) sans toucher au cœur.
