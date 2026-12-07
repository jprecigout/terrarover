# ADR 0008 — Injection des ports (`Box<dyn>` dans le cœur, génériques dans les pilotes) et erreur commune `PortError`

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

`CLAUDE.md` autorise l'injection par génériques ou par `Box<dyn Trait>`, jamais par globales,
et impose des erreurs typées (`thiserror`) dans les bibliothèques. `Rover` dépend d'une dizaine
de ports ; les pilotes de puces dépendent des traits `embedded-hal`. Il faut choisir une forme
d'injection et une forme d'erreur qui restent lisibles et compatibles avec les objets-traits.

## Décision

1. **Cœur** : `Rover` reçoit ses ports dans `RoverPorts` sous forme de `Box<dyn Port>` (ports
   possédés par le thread de contrôle) et `Arc<dyn Port>` (ports partagés : `Clock`,
   `EmergencyStop`, `Camera`). Les stratégies de conduite sont des `Box<dyn DriveMode>`.
2. **Pilotes de puces** (`terrarover_hardware::chips`) : génériques sur les traits
   `embedded-hal` (`Pca9685<I2C: I2c>`), monomorphisés.
3. **Erreurs** : tous les ports renvoient `Result<T, PortError>`, enum `#[non_exhaustive]` du cœur
   (`Communication`, `Timeout`, `InvalidData`, `Unavailable`) avec la cause d'origine conservée en
   `source()` (`Box<dyn Error + Send + Sync>`). Chaque crate adaptateur a ses propres erreurs
   `thiserror` (ex. `Pca9685Error`) converties en `PortError` à la frontière.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| `Rover<D: Drivetrain, P: Servo, T: Servo, U: DistanceSensor, ...>` | 9 à 11 paramètres génériques propagés dans tout le code de composition et les tests ; gain de performance nul à 20 Hz (un appel virtuel coûte quelques nanosecondes). |
| Type d'erreur associé par port (`type Error`) | Rend les objets-traits verbeux (`Box<dyn Drivetrain<Error = X>>`), oblige `Rover` à être générique sur chaque erreur ou à les effacer de toute façon. |
| `anyhow::Error` dans les ports | Interdit dans les bibliothèques par `CLAUDE.md` ; perte de la possibilité de réagir selon le type (timeout vs bus). |
| `dyn` aussi pour les pilotes de puces | Les traits `embedded-hal` sont conçus pour la généricité ; `embedded-hal-mock` s'y branche directement. |

## Conséquences

- ✅ Composition lisible dans le binaire et dans les tests ; changement de mode à chaud trivial.
- ✅ Le cœur peut distinguer les erreurs (ex. compter les `Timeout` capteurs avant `Fault`).
- ⚠️ Les ports doivent rester « object-safe » : pas de méthodes génériques ni de `Self: Sized`
  dans les traits de ports (vérifié en revue).
- ⚠️ Allocation unique de chaque port au démarrage ; aucune allocation dans le cycle.
