# Documentation de TerraRover

TerraRover est une voiture robot 4 roues motrices (kit Freenove 4WD Smart Car) pilotée par un
Raspberry Pi 3 ou Zero 2 W, écrite en Rust. Les règles du projet sont dans
[`CLAUDE.md`](../CLAUDE.md), qui fait foi.

## Documents

| Document | Contenu |
|---|---|
| [architecture.md](architecture.md) | Vue d'ensemble hexagonale, crates, ports (signatures Rust), flux de données, machine d'états, arrêt sûr, concurrence, caméra, configuration, tests |
| [design-patterns.md](design-patterns.md) | Patterns retenus (nom, module, raison, alternatives, diagramme) et patterns écartés |
| [materiel.md](materiel.md) | Inventaire, brochage, adresses I²C, constantes électriques, points à confirmer — **fait foi pour le matériel** |
| [deploiement.md](deploiement.md) | Compilation croisée, archive, installation et mise à jour sur le Pi (service systemd), client navigateur (clé, certificat, activation, mode d'emploi de la page), désinstallation, tests des scripts, dépannage |
| [protocole-trp.md](protocole-trp.md) | Protocole TRP du client navigateur : HTTPS, poignée de main Noise, trames, messages (indices postcard), acquittements, délais et sûreté, fin de session et reconnexion, vidéo, compatibilité, limites |
| [protocole-freenove.md](protocole-freenove.md) | Protocole TCP du client Freenove (commandes `CMD_*`, télémétrie, vidéo), conversions, écarts et limites de sécurité |
| [adr/](adr/) | Décisions d'architecture |
| [assets/logo/](assets/logo/) | Logo : bannière du README (`terrarover-banner.svg`), icône (`terrarover-icon.svg`), version monochrome pour l'impression 3D (`terrarover-print.svg`) |

## Décisions d'architecture (ADR)

| N° | Titre | Statut |
|---|---|---|
| [0001](adr/0001-architecture-hexagonale.md) | Architecture hexagonale (ports & adaptateurs) | accepté |
| [0002](adr/0002-decoupage-workspace.md) | Découpage du workspace Cargo | accepté |
| [0003](adr/0003-concurrence-threads-synchrones.md) | Threads synchrones, pas de runtime async | accepté |
| [0004](adr/0004-acces-materiel-linux.md) | Accès matériel : `linux-embedded-hal` + `gpiocdev`, pilotes génériques `embedded-hal` | accepté |
| [0005](adr/0005-camera-processus-rpicam-vid.md) | Caméra : processus enfant `rpicam-vid` | accepté |
| [0006](adr/0006-compilation-croisee-cross.md) | Compilation croisée `aarch64` avec `cross` | accepté |
| [0007](adr/0007-chaine-arret-sur.md) | Chaîne d'arrêt sûr en défense en profondeur | accepté |
| [0008](adr/0008-injection-ports-et-erreurs.md) | Injection des ports et erreur commune `PortError` | accepté |
| [0009](adr/0009-protocole-telecommande-freenove.md) | Télécommande : protocole TCP Freenove d'abord | accepté |
| [0010](adr/0010-vitesse-normalisee-sans-odometrie.md) | Vitesse en rapport normalisé, sans odométrie ; vitesse nulle = frein | accepté |
| [0011](adr/0011-declenchement-watchdog.md) | Déclenchement du watchdog : `TripFlag` partagé et `Command::WatchdogTripped` | accepté |
| [0012](adr/0012-indicateurs-possedes-par-observateur.md) | Buzzer et LED possédés par le seul `IndicatorObserver` | accepté |
| [0013](adr/0013-frein-de-test-a-la-reprise.md) | Frein de test écrit par `handle_command` lors d'une reprise après panne (amende l'ADR 0011) | accepté |
| [0014](adr/0014-detection-perte-de-lien-freenove.md) | Détection de la perte de lien du protocole Freenove : keepalive TCP, `idle_timeout`, réessais (amende les ADR 0007 et 0009) | accepté |
| [0015](adr/0015-protocole-maison-trp.md) | Protocole maison TRP pour un client navigateur : HTTPS, WebSocket, Noise `NNpsk0`, heartbeat, acquittements, vidéo ; Freenove suspendu pendant une session TRP (complète les ADR 0009 et 0014) | accepté |
| [0016](adr/0016-correlation-des-commandes.md) | Corrélation des commandes et de leur résultat dans le cœur : `Request`, `RequestId`, `CommandOutcome` (amende l'ADR 0009) | accepté |

Format d'un ADR : statut, date, **Contexte**, **Décision**, **Alternatives considérées**,
**Conséquences**. Un ADR accepté n'est pas modifié : on le remplace par un nouvel ADR qui le
déclare « remplacé ».

## Conventions

- Documentation en français ; code, identifiants et doc-comments en anglais.
- Tous les diagrammes en Mermaid (blocs ` ```mermaid `), aucune image.
- La documentation est mise à jour dans le même commit que le code qu'elle décrit.
