# ADR 0001 — Architecture hexagonale (ports & adaptateurs)

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

TerraRover pilote du matériel (PCA9685, ADS7830, GPIO, SPI, caméra CSI) depuis un Raspberry Pi,
mais l'essentiel de sa valeur est dans la logique : modes de conduite, sûreté, machine d'états.
`CLAUDE.md` exige que le cœur ne connaisse aucun matériel, que chaque périphérique soit derrière
un trait, que chaque adaptateur ait un équivalent simulé et que l'injection se fasse sans
globales. Le développement se fait surtout sur PC ; l'accès au rover est intermittent et chaque
essai sur cible est coûteux (batterie, risque de chute du rover).

## Décision

Adopter l'architecture hexagonale :

1. Le **cœur** (`terrarover-core`) contient le domaine et les services applicatifs ; il ne
   dépend que de `std`, `thiserror`, de la façade `tracing` et optionnellement de `serde`.
2. Les **ports sortants** sont des traits du cœur (`Drivetrain`, `Servo`, `DistanceSensor`,
   `LineSensor`, `LightSensor`, `BatteryMonitor`, `Buzzer`, `LedStrip`, `Camera`, `Clock`,
   `EmergencyStop`, `RoverObserver`), exprimés dans les unités du domaine (`Speed`, `Angle`,
   `Distance`, `Voltage`, `Timestamp`).
3. Le **port entrant** est le type de donnée `Command` et la façade `Rover`
   (`handle_command`, `tick`).
4. Les **adaptateurs** vivent dans des crates distincts : matériel Linux, simulation, réseau.
   Le binaire est la seule racine de composition.
5. Le temps est un port (`Clock`) : aucune logique du cœur n'appelle `Instant::now()` ni `sleep`.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Architecture en couches (matériel → services → application) | Le domaine dépend du matériel ; tests sur PC impossibles sans `cfg` partout. |
| Code direct sur `linux-embedded-hal`/`rppal` dans la logique (style du code Freenove) | Non testable hors Pi, couplage à une bibliothèque et à une carte. |
| Traits `embedded-hal` comme seuls ports du cœur | Trop bas niveau (broches, bus) : le cœur raisonnerait en registres et en fronts GPIO ; un mode de conduite ne doit voir que des distances et des vitesses. `embedded-hal` reste utilisé **dans** les adaptateurs (ADR 0004). |
| Acteurs / micro-services (un processus par capteur) | Complexité et mémoire disproportionnées pour un Zero 2 W. |

## Conséquences

- ✅ Tout le comportement (modes, sûreté, transitions) se teste sur PC avec `terrarover-sim` et
  une horloge manuelle, de façon déterministe.
- ✅ Changer de bibliothèque d'accès matériel ou de carte n'affecte que `terrarover-hardware`.
- ✅ Un nouveau protocole de télécommande est un nouvel adaptateur produisant des `Command`.
- ⚠️ Plus de types et de conversions qu'un script direct : chaque port impose une traduction
  d'unités dans l'adaptateur (c'est aussi l'endroit unique où vit le calibrage).
- ⚠️ Discipline de revue nécessaire : toute dépendance matérielle ajoutée à `terrarover-core`
  est un refus bloquant.
