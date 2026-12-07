# ADR 0011 — Déclenchement du watchdog de boucle : `TripFlag` partagé et `Command::WatchdogTripped`

- **Statut** : accepté (décision de l'utilisateur)
- **Date** : 2026-12-07
- **Décideurs** : utilisateur, sur proposition de software-architect
- **Complète** : ADR 0007 (couche 4)
- **Amendé par ADR 0013**

## Contexte

La couche 4 de la chaîne d'arrêt sûr (ADR 0007) laissait deux questions ouvertes
(`architecture.md` § 9.3) :

1. **Course coupure / écriture** : `cut_all()` écrit `ALL_LED_OFF_H` (bit de coupure totale),
   mais une écriture normale d'un canal (`LEDn_OFF_H` < `0x10`) efface le bit de coupure de ce
   canal. Un cycle de contrôle déjà engagé dans `set_wheels` au moment de la coupure peut donc
   réalimenter les moteurs.
2. **Information du cœur** : le `Rover` doit passer en `Halted(LoopStalled)` quand sa boucle
   reprend, sans que le cœur dépende d'un mécanisme de concurrence propre au runtime.

## Décision

1. **Drapeau partagé `TripFlag`** (`core::safety`, `AtomicBool` + compteur `AtomicU64` exposé par `trip_count()`, qui invalide le cache des canaux moteurs à chaque déclenchement) détenu en `Arc` par le
   superviseur, les adaptateurs PCA9685 et le runtime. Il ne fait **pas** partie de `RoverPorts`.
2. **Deux parades cumulées** contre la course :
   - `PcaDrivetrain` et `PcaServo` relisent le drapeau juste avant chaque transaction I²C et
     refusent l'écriture (`PortError::Unavailable`) tant qu'il est levé ;
   - le superviseur lève le drapeau **avant** `cut_all()`, puis répète `cut_all()` à chaque
     période (50 ms) tant que le drapeau est levé.
3. **Notification du cœur par commande** : le superviseur envoie `Command::WatchdogTripped` sur
   le canal de commandes existant (`SyncSender<Command>` cloné), en réessayant à chaque période
   jusqu'au succès si le canal est plein. Le `Rover` passe en `Halted(LoopStalled)` **sans écrire
   sur les actionneurs**.
4. **Levée du drapeau** : quand `Rover::handle_command(Resume)` est accepté depuis
   `Halted(LoopStalled)`, le runtime (thread de contrôle) appelle `TripFlag::clear()` avant le
   `tick` suivant ; le superviseur cesse alors ses coupures répétées. `handle_command` n'écrit
   jamais sur les actionneurs, ce qui garantit l'ordre « drapeau abaissé, puis écriture ».

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Une seule parade : relecture du drapeau par l'adaptateur | Fenêtre résiduelle « drapeau lu, coupure, écriture » non refermée. |
| Une seule parade : coupure répétée | Chaque cycle de contrôle pourrait réalimenter les moteurs jusqu'à 50 ms entre deux coupures, indéfiniment. |
| `Arc<Heartbeat>` (ou le drapeau) dans `RoverPorts`, le `Rover` battant et lisant lui-même | Fait entrer un détail de concurrence du runtime dans la façade du cœur ; un état du rover modifié hors du canal de commandes est plus difficile à tester et à rejouer. |
| Canal dédié superviseur → contrôle | Second point de réception à vider dans la boucle ; aucun gain par rapport à une variante de `Command`. |
| Verrou commun entre adaptateurs et arrêt d'urgence | Contraire au principe d'indépendance de l'arrêt d'urgence (ADR 0007). |

## Conséquences

- ✅ Exposition à une réalimentation après coupure bornée à une période superviseur (50 ms).
- ✅ Le cœur reste piloté uniquement par des `Command` : le scénario « watchdog déclenché puis
  `Resume` » se teste sur PC avec `terrarover-sim` (un `TripFlag` est passé aux adaptateurs simulés).
- ✅ `RoverPorts` ne contient que des ports métier.
- ⚠️ Les adaptateurs PCA9685 dépendent de `core::safety::TripFlag` (dépendance vers le cœur,
  sens conforme à l'ADR 0002).
- ⚠️ Tant que le drapeau est levé, toute écriture moteur ou servo échoue : le `Rover` ne doit pas
  en écrire en `Halted(LoopStalled)` (sinon passage en `Fault`) ; vérifié par un test de scénario.
- ⚠️ Si le canal reste plein durablement, `Halted(LoopStalled)` est retardé, mais les moteurs
  restent coupés par les coupures répétées.
