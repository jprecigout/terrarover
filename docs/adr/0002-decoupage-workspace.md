# ADR 0002 — Découpage du workspace Cargo

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect
- **Complété par** : ADR 0015 (sixième crate `terrarover-trp` : bibliothèque de protocole sans E/S, ni cœur ni adaptateur, indépendante du cœur et compilée aussi en WebAssembly ; `terrarover-remote` en dépendra, ce que la règle 1 n'interdit pas ; septième crate `terrarover-pilot-web` : client navigateur en WebAssembly, qui ne dépend que de `terrarover-trp` et n'est la dépendance d'aucun crate en production — le binaire intègre sa page construite par `build.rs`, étape 7 de l'ADR 0015 ; le binaire `terrarover` en dépend en `dev-dependency` pour ses tests d'intégration, `tests/pilot_client.rs`, ADR 0015 note 51)

## Contexte

L'architecture hexagonale (ADR 0001) doit se traduire par des frontières que le compilateur fait
respecter : un module privé peut être contourné, une dépendance de crate absente ne le peut pas.
Il faut aussi garder des temps de compilation raisonnables (compilation croisée, CI) et éviter
un émiettement en micro-crates.

## Décision

Workspace Cargo (`resolver = "3"`, édition 2024, versions centralisées dans
`[workspace.dependencies]`) composé de cinq crates dans `crates/` :

| Crate | Type | Contenu | Dépend de |
|---|---|---|---|
| `terrarover-core` | lib | unités, ports, commandes, événements, machine d'états, modes, sûreté, façade `Rover` | — (std, `thiserror`, `tracing`, `serde` optionnel) |
| `terrarover-hardware` | lib | adaptateurs Linux, pilotes de puces génériques `embedded-hal`, `HardwareBuilder` | core |
| `terrarover-sim` | lib | adaptateurs simulés, `ManualClock`, `SimWorld`, injection de pannes | core |
| `terrarover-remote` | lib | protocole TCP Freenove (commandes, vidéo) | core |
| `terrarover` | bin | configuration, composition, threads, signaux, journalisation, `terrarover stop` | core, hardware, remote ; sim (feature `sim`) |

Règles :

1. Aucun crate adaptateur ne dépend d'un autre crate adaptateur (`hardware` ⟂ `sim` ⟂ `remote`).
2. Les tests d'intégration du cœur (`crates/terrarover-core/tests/`) utilisent `terrarover-sim`
   en `dev-dependency` ; les tests unitaires internes du cœur n'en dépendent pas (un cycle de
   dev-dependency compilerait deux versions incompatibles de `terrarover-core`).
3. La configuration est découpée : `RoverConfig` (comportement) dans le cœur,
   `HardwareConfig` (brochage, adresses) dans `terrarover-hardware`, assemblage TOML dans le
   binaire. `serde` est derrière une feature dans le cœur.
4. Tous les crates portent `#![forbid(unsafe_code)]` et `#![warn(missing_docs)]`.
5. Le binaire avec `--features sim` tourne sur PC avec le monde simulé (démonstration, essais
   du protocole réseau sans rover).

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Un seul crate avec modules et features | Frontières non vérifiées par le compilateur ; les dépendances Linux contaminent la compilation des tests du cœur. |
| Séparer `domain` et `application` en deux crates | Aucune frontière utile à cette taille ; double maintenance des réexportations. |
| Un crate par périphérique (`terrarover-motors`, `terrarover-ultrasonic`…) | Émiettement : ils partagent bus, configuration et builder ; temps de compilation et coût de maintenance accrus sans bénéfice de découplage. |
| Mettre les adaptateurs simulés dans le cœur (`#[cfg(test)]`) | Indisponibles pour le binaire `--features sim` et pour les autres crates. |
| Mettre `terrarover-remote` dans le binaire | Le protocole ne serait plus testable isolément et le binaire mélangerait composition et logique. |

## Conséquences

- ✅ Le sens des dépendances est garanti par Cargo : une fuite matérielle dans le cœur ne compile pas.
- ✅ `cargo test -p terrarover-core` est rapide et n'a besoin d'aucune bibliothèque Linux spécifique.
- ✅ `terrarover-hardware` compile aussi sur PC (les pilotes de puces se testent avec `embedded-hal-mock`).
- ⚠️ Les types partagés (ex. `WheelSpeeds`) doivent vivre dans le cœur, même s'ils ne servent qu'à
  deux adaptateurs.
- ⚠️ Toute création de crate supplémentaire passe par un nouvel ADR.
