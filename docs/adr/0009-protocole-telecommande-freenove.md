# ADR 0009 — Télécommande : compatibilité avec le protocole TCP Freenove d'abord

- **Statut** : proposé
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

Le kit est livré avec un client de pilotage (PC et mobile) qui parle au serveur Python Freenove :

- port **5000** : lignes texte terminées par `\n`, champs séparés par `#`
  (ex. `CMD_MOTOR#d1#d2#d3#d4`, `CMD_SERVO#n#angle`, `CMD_MODE#n`, `CMD_BUZZER#0|1`,
  `CMD_LED#…`) ; le serveur renvoie la télémétrie dans le même format (`CMD_POWER#v`,
  `CMD_MODE#3#distance`…) ;
- port **8000** : images JPEG, chacune précédée de sa longueur sur 4 octets petit-boutiste.

Le protocole n'a ni authentification, ni heartbeat, ni acquittement. Disposer d'un client dès le
début permet d'essayer le rover sans écrire d'application.

## Décision

- `terrarover-remote` implémente le protocole Freenove comme **adaptateur entrant/sortant** :
  - `freenove::protocol` : analyse pure `parse_line(&str) -> Result<Option<Command>, ProtocolError>`
    et encodage `encode_event(&RoverEvent) -> Option<String>` ; conversions d'unités à la
    frontière (duty ±4095 → `Speed`, angle Freenove 0–180 → `Angle` centré, numéro de mode →
    `ModeKind`) ;
  - `command_server` : un client à la fois, lecture avec timeout, `Command::LinkLost` à la
    déconnexion ; messages inconnus ou invalides journalisés et ignorés ;
  - `video_server` : diffusion de `Camera::latest_frame()`.
- Écoute sur le réseau local uniquement (adresse configurable) ; l'absence d'authentification
  est documentée comme limite.
- Un protocole maison (heartbeat, acquittements, versionnement) sera un **second adaptateur**,
  sans modification du cœur (nouvel ADR le moment venu).

## Alternatives considérées

| Alternative | Pourquoi écartée (pour l'instant) |
|---|---|
| Protocole maison d'emblée (WebSocket/JSON, gRPC) | Exige d'écrire un client avant le premier essai ; dépendances plus lourdes. |
| Pas de télécommande, modes autonomes seulement | Ne permet ni le pilotage manuel ni les essais pas à pas. |
| Intégrer le protocole au binaire | Non testable isolément ; mélange composition et logique. |

## Conséquences

- ✅ Le client officiel fonctionne avec le rover Rust dès les premières versions.
- ✅ L'analyse du protocole est testable sans réseau.
- ⚠️ Sécurité : quiconque sur le réseau local peut piloter le rover ; à restreindre (pare-feu,
  liaison sur une interface dédiée) et à corriger par le protocole maison.
- ⚠️ Sans heartbeat Freenove, la sûreté repose sur la détection de déconnexion TCP et sur le
  timeout de commande configurable (ADR 0007). Le comportement exact du client (répétition des
  ordres pendant l'appui) est **à vérifier**.
- ⚠️ La liste complète des commandes `CMD_*` et leurs paramètres sont à relever dans le code
  Freenove lors de l'implémentation et consignés dans `docs/protocole-freenove.md`.
