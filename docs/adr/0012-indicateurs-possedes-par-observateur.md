# ADR 0012 — Buzzer et LED possédés par le seul `IndicatorObserver`

- **Statut** : accepté (décision de l'utilisateur)
- **Date** : 2026-12-07
- **Décideurs** : utilisateur, sur proposition de software-architect

## Contexte

La première version de `RoverPorts` contenait `buzzer` et `leds` (optionnels), alors que
`IndicatorObserver` devait aussi les piloter pour signaler les états (alerte batterie, arrêt
d'urgence). Deux propriétaires pour un même port posent problème : en Rust, un `Box<dyn Buzzer>`
ne peut pas être détenu à deux endroits sans partage (`Arc<Mutex<_>>`), et les demandes de
l'opérateur (`CMD_BUZZER`, `CMD_LED`) entreraient en conflit avec les signaux d'état sans arbitre
unique. Ces indicateurs ne participent pas à la sûreté.

## Décision

- `Buzzer` et `LedStrip` restent des ports du cœur, mais sont **retirés de `RoverPorts`** ; leur
  seul propriétaire est `IndicatorObserver` (`core::event`), abonné au `Rover` par `subscribe`.
- Les commandes `Command::SetBuzzer(bool)` (renommée depuis `Buzzer`) et `Command::SetLeds(Rgb)`
  ne touchent aucun port dans `Rover` : elles sont republiées en
  `RoverEvent::IndicatorRequested(IndicatorRequest)`.
- `IndicatorObserver` arbitre seul : les signaux d'état prioritaires (arrêt d'urgence, batterie
  critique) priment sur les demandes de l'opérateur ; il éteint buzzer et LED en `ShuttingDown`
  et à son `Drop`.
- Ses erreurs de port sont journalisées et n'ont aucun effet sur la machine d'états.
- `HardwareBuilder` rend les adaptateurs d'indicateurs à part (`IndicatorPorts`), hors `RoverPorts`.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Ports dans `RoverPorts`, le `Rover` pilote directement | La façade grossit d'une logique de signalisation sans lien avec la conduite ; l'observateur ne pourrait plus signaler les états. |
| Partage `Arc<Mutex<Box<dyn Buzzer>>>` entre `Rover` et observateur | Verrou dans le chemin du cycle, arbitrage des priorités dispersé. |
| Thread dédié aux indicateurs avec son propre canal | Thread et canal supplémentaires pour deux sorties non critiques. |

## Conséquences

- ✅ Un seul propriétaire, un seul arbitre ; `RoverPorts` ne contient que ce dont la conduite a besoin.
- ✅ Les indicateurs se testent en isolant `IndicatorObserver` avec des événements construits.
- ⚠️ Les motifs temporisés (bip court, clignotement) ne peuvent avancer qu'à la réception d'un
  événement : ils s'appuient sur la télémétrie périodique (horodatée) comme base de temps, d'où
  une résolution égale à la période de télémétrie.
- ⚠️ `Command::Buzzer` devient `Command::SetBuzzer` : à refléter dans l'adaptateur Freenove (ADR 0009).
