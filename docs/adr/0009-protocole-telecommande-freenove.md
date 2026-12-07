# ADR 0009 — Télécommande : compatibilité avec le protocole TCP Freenove d'abord

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect
- **Amendé par** : ADR 0014 (détection de la perte de lien : `command_server` et Conséquences)
- **Complété par** : ADR 0015 (protocole maison TRP, proposé) ; ADR 0016 (corrélation des commandes, proposé : lève « sans modification du cœur » pour ce seul point)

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
    *écart d'implémentation* : `parse_line` n'est plus publique (utilitaire de test) ; l'analyse passe par
    `Session::handle_line` (état de connexion) et `parse_message`, voir `architecture.md` § 3.2 ;
  - `command_server` : un client à la fois, lecture avec timeout, `Command::LinkLost` à la
    déconnexion ; messages inconnus ou invalides journalisés et ignorés ;
    *amendé par ADR 0014* (keepalive TCP, `idle_timeout`, réessai de `LinkLost` et `Stop`) ;
  - `video_server` : diffusion de `Camera::latest_frame()`.
- Ordres des roues mecanum du client (`CMD_M_MOTOR`, `CMD_CAR_ROTATE` sans rotation continue) :
  **convertis en conduite classique** dans l'adaptateur (mélange Freenove, saturation par roue,
  moyenne avant/arrière par côté) ; ce qu'un châssis classique ne peut pas réaliser (translation
  latérale pure, rotation continue) donne `Command::Stop`. Le cœur ne connaît pas le mecanum.
  Alternatives écartées : tout traduire en `Stop` (le client, qui démarre en mode mecanum, ne
  pilotait rien), imposer de basculer le client en roues classiques. Décision de l'utilisateur,
  2026-12-07 ; détail dans `protocole-freenove.md` § 2.2.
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
- ⚠️ Sans heartbeat Freenove, la sûreté repose sur la détection de perte de lien et sur le
  timeout de commande configurable (ADR 0007). Comportement du client **vérifié**
  (`Client/Main.py`, [protocole-freenove.md](../protocole-freenove.md) § 6) : un seul
  `CMD_MOTOR` à l'appui d'une touche, aucune répétition pendant l'appui, `CMD_MOTOR#0#0#0#0`
  au relâchement, `CMD_POWER` toutes les 60 s. Conséquences tirées par l'ADR 0014 : pas de
  timeout de lecture court, keepalive TCP et `idle_timeout` de 75 s ; `command_timeout` vaut
  5 s par défaut (décision de l'utilisateur, 2026-12-07) : une touche maintenue roule au plus
  5 s.
- ✅ Le client PC démarre en mode roues mecanum : `CMD_M_MOTOR` est converti en conduite
  classique (mélange Freenove puis moyenne par côté ; translation latérale → `Stop`), le client
  n'a pas besoin d'être basculé en roues classiques ; `CMD_CAR_ROTATE` (rotation continue)
  reste traduit en `Stop` (décision de l'utilisateur, 2026-12-07,
  [protocole-freenove.md](../protocole-freenove.md) § 2.2).
- ✅ La liste des commandes `CMD_*`, leurs paramètres et les écarts avec le serveur Python sont
  relevés dans [protocole-freenove.md](../protocole-freenove.md).
