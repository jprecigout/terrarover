# ADR 0007 — Chaîne d'arrêt sûr en défense en profondeur

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect
- **Amendé par** : ADR 0014 (détection de la perte de lien du protocole Freenove, couche 2)
- **Complété par** : ADR 0015 (couche « 2 bis » : lien du client navigateur TRP, homme mort,
  `SessionGuard` ; `architecture.md` § 9)

## Contexte

Un rover qui continue à rouler sans contrôle peut tomber d'une table, heurter une personne ou
s'endommager. Faits matériels déterminants (`materiel.md`) :

- le PCA9685 **conserve ses sorties** tant qu'il est alimenté, même si le processus, le système
  ou le Pi s'arrête ; le watchdog matériel du SoC redémarre le Pi sans réinitialiser le PCA9685 ;
- le registre `ALL_LED_OFF_H` (bit 4) coupe toutes les sorties en une seule écriture I²C ;
- l'existence d'une broche `OE` du PCA9685 reliée à un GPIO n'est pas connue ;
- le client Freenove n'envoie pas de heartbeat.

Aucune mesure isolée ne couvre tous les modes de défaillance (perte réseau, bogue logique,
blocage du bus I²C, panique, SIGKILL, plantage du noyau).

## Décision

Sept couches indépendantes, de la plus fine à la plus grossière :

1. **Timeout de commande** (`core::safety::Deadline`) : en `Active(Manual)`, sans `Drive` frais
   depuis `command_timeout` → `brake()` et `Idle`.
2. **Perte de lien** : l'adaptateur réseau émet `Command::LinkLost` à la déconnexion ou au
   timeout de lecture ; avec `require_heartbeat`, absence de tout message depuis `link_timeout`
   → `Idle`. S'applique aussi aux modes autonomes.
   *Amendé par ADR 0014* : pour le protocole Freenove, la détection est la déconnexion ou
   l'erreur d'E/S, le keepalive TCP et `remote.idle_timeout` (75 s), pas un timeout de lecture court.
3. **Batterie critique** : tension filtrée (médiane glissante, pour ignorer les chutes dues aux
   appels de courant) sous le seuil pendant une durée de grâce → `Halted(BatteryCritical)` ;
   `Resume` exige seuil + hystérésis.
4. **Watchdog de boucle** : le thread `control` publie un battement (`Heartbeat`, atomique) à
   chaque cycle ; si le battement a plus de `loop_watchdog_timeout` (5 cycles), le thread
   `supervisor` lève le `TripFlag`, appelle `EmergencyStop::cut_all()` et envoie
   `Command::WatchdogTripped` (→ `Halted(LoopStalled)`). `PcaEmergencyStop` utilise **un
   descripteur I²C dédié**, sans verrou partagé avec les adaptateurs normaux. Détails, parades
   contre la course coupure/écriture et levée du drapeau : ADR 0011.
5. **RAII** : `Drop` de `Rover` (frein) et de `PcaDrivetrain` (canaux moteurs à 0). Le profil
   `release` garde `panic = "unwind"`.
6. **Signaux** : SIGINT/SIGTERM → `Command::Shutdown` → séquence d'arrêt ordonnée et `join`.
   Panique détectée au `join` → `cut_all()` puis sortie en erreur.
7. **systemd** : sous-commande `terrarover stop` (ouvre le bus, écrit `ALL_LED_OFF`) utilisée en
   `ExecStartPre=` (état sûr au démarrage, y compris après un redémarrage par watchdog matériel)
   et `ExecStopPost=` (après tout arrêt, y compris SIGKILL ou OOM). `Restart=on-failure` avec
   limite de fréquence.

Les règles 1 à 3 sont de la logique pure du cœur, testée avec `ManualClock` ; la règle 4 a sa
partie décisionnelle (`LoopWatchdog::is_stalled`) dans le cœur.

Le freinage normal (`brake`, entrées des ponts en H à 4095) et la coupure d'urgence (sorties à 0,
roue libre) sont deux actions distinctes : la coupure d'urgence coupe aussi les servos.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Uniquement `Drop` | Ne couvre ni SIGKILL, ni `abort`, ni blocage du thread, ni plantage système. |
| Watchdog dans le même thread que la boucle | Ne détecte pas un blocage de ce thread. |
| Arrêt d'urgence via le même adaptateur/verrou que les moteurs | Inopérant si le thread de contrôle est bloqué en détenant le verrou du bus. |
| Timeout de commande obligatoire en toutes circonstances | Incompatible avec le client Freenove (pas de heartbeat) ; rendu configurable, la perte de lien restant toujours active. |
| `systemd` `WatchdogSec=` seul | Redémarre le service mais ne coupe pas les moteurs entre-temps ; peut compléter la couche 4 plus tard (`sd_notify` par le superviseur). |

## Conséquences

- ✅ Chaque mode de défaillance identifié a au moins une couche qui arrête les moteurs.
- ✅ Les règles logiques sont testables sur PC, y compris les pannes injectées (`FaultInjector`).
- ⚠️ **Risque résiduel** : Pi figé ou privé d'alimentation alors que la carte moteur reste
  alimentée → les moteurs gardent leur dernière consigne jusqu'au redémarrage. Seule une coupure
  matérielle (broche `OE` du PCA9685 sur un GPIO avec tirage vers « désactivé », ou interrupteur
  d'alimentation moteurs) l'éliminerait : **à étudier** après vérification du PCB.
- ⚠️ Un deuxième descripteur I²C pour l'arrêt d'urgence : deux écrivains possibles sur le PCA9685,
  acceptable car l'arrêt d'urgence n'écrit que la coupure globale et le noyau sérialise les
  transactions.
- ⚠️ Le descripteur dédié ne protège que des verrous en espace utilisateur : si le bus I²C est
  lui-même figé (transfert noyau bloqué, SDA tenue basse), la couche 4 est inopérante et seule
  une coupure matérielle couvre ce cas.
- ⚠️ Une écriture normale d'un canal efface son bit de coupure : un cycle de contrôle engagé au
  moment de la coupure pourrait réalimenter les moteurs. Parade retenue (ADR 0011) : relecture du
  `TripFlag` par les adaptateurs PCA9685 avant chaque écriture **et** coupure répétée par le
  superviseur tant que le drapeau est levé (exposition bornée à une période superviseur).
- ⚠️ Le réglage des délais (`command_timeout` 5 s depuis la décision de l'utilisateur
  consignée dans l'ADR 0014, `link_timeout` 2 s, watchdog 250 ms) est à valider sur le rover réel.
