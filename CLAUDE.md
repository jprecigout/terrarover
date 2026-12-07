# CLAUDE.md — TerraRover

TerraRover est une voiture robot 4 roues motrices (4WD Smart Car) pilotée par un Raspberry Pi, écrite en **Rust**.

## Matériel

- **Carte cible** : Raspberry Pi 3 ou Raspberry Pi Zero 2 W (tous deux en `aarch64`, cible `aarch64-unknown-linux-gnu`). Le code ne doit pas dépendre d'une carte précise : la différence se règle par configuration.
- **Kit** : carte « 4WD Smart Car Board for Raspberry Pi », 4 moteurs DC à réduction, 2 servos (pan/tilt caméra), module de suivi de ligne, capteur à ultrasons, caméra, carte de connexion.
- Le brochage, les adresses I²C et les composants de la carte (contrôleur PWM, ADC, etc.) sont à **vérifier sur la documentation du fabricant** avant d'être codés. Toute valeur vérifiée est consignée dans `docs/materiel.md`, qui fait foi.

## Langues

- **Code en anglais** : identifiants, commentaires, doc-comments `///`, messages de log, messages d'erreur.
- **Tout le reste en français** : documentation dans `docs/`, README, messages de commit (description), descriptions de PR, revues de code, échanges avec l'utilisateur.

## Architecture et découplage

- Le cœur métier (pilotage, évitement d'obstacles, suivi de ligne, navigation) ne connaît **aucun matériel** : il dépend uniquement de traits (ports). Le matériel est branché via des adaptateurs (architecture hexagonale / ports & adapters).
- Chaque périphérique (moteurs, servos, ultrasons, suivi de ligne, caméra) est derrière un trait ; s'appuyer sur `embedded-hal` quand il couvre le besoin.
- Chaque adaptateur matériel a un équivalent simulé (mock) pour que tout le cœur soit testable sur un PC, sans Raspberry Pi.
- L'injection de dépendances se fait par les génériques ou `Box<dyn Trait>` à la construction, jamais par des globales.
- Les décisions d'architecture structurantes sont consignées en ADR dans `docs/adr/` (agent `software-architect`).

## Design patterns

- Favoriser les design patterns reconnus quand ils simplifient : Strategy (modes de conduite), State (machine d'états du rover), Observer (événements capteurs), Command (ordres de pilotage), Adapter (pilotes matériels), Builder (configuration), Facade, Newtype, RAII, typestate.
- Chaque pattern utilisé est **nommé dans le code** (doc-comment du type concerné) **et documenté** dans `docs/design-patterns.md` : nom du pattern, où il est utilisé (chemin du module), pourquoi il a été choisi, diagramme Mermaid. Ajouter un pattern au code sans mettre à jour ce fichier rend le travail incomplet.

## Bonnes pratiques Rust

- Rust stable, édition la plus récente ; workspace Cargo.
- Erreurs typées avec `thiserror` dans les bibliothèques, `anyhow` uniquement dans le binaire. `unwrap()`/`expect()` réservés aux tests et aux invariants prouvés (avec un commentaire qui le justifie).
- Pas de `unsafe` sans un commentaire `// SAFETY:` qui justifie chaque invariant.
- Respecter les Rust API Guidelines (nommage, conversions `From`/`TryFrom`, traits standards dérivés).
- Préférer l'emprunt au clonage, les types forts (newtypes : `Speed`, `Angle`, `Distance`) aux primitives nues.
- Tests unitaires dans chaque module (`#[cfg(test)]`), tests d'intégration dans `tests/` avec les adaptateurs simulés.

## Commentaires obligatoires

- Chaque crate commence par `#![warn(missing_docs)]` ; tout élément public a un doc-comment `///` (rôle, paramètres, erreurs `# Errors`, paniques `# Panics`, exemple si utile).
- Chaque module a un `//!` qui explique sa responsabilité.
- Toute logique non triviale (calcul, temporisation, protocole matériel, unité physique) a un commentaire qui explique le *pourquoi*.
- Un code non commenté est refusé en revue.

## Formatage et qualité

Avant toute revue, ces commandes passent sans erreur ni avertissement :

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all
cargo test --all --all-features
```

La seconde commande de test exécute aussi les tests derrière des features non activées par défaut (notamment `sim` du binaire `terrarover`).

Le formatage est fait exclusivement par `rustfmt` (configuration dans `rustfmt.toml`).

## Documentation

- Toute la documentation va dans le dossier `docs/` (hors README à la racine).
- **Tous les diagrammes sont en Mermaid** (blocs ```` ```mermaid ````) : architecture, séquences, machines d'états, câblage logique. Aucune image de diagramme.
- La doc est mise à jour dans le même commit que le code qu'elle décrit.

## Revue de code avant commit

Aucun commit sans revue. Pour chaque changement :

1. Les commandes de la section « Formatage et qualité » passent.
2. Une revue est faite par l'agent `rust-senior-developer` (et par `software-architect` si le changement touche l'architecture, un trait public ou le découpage en crates).
3. Les remarques bloquantes sont corrigées, puis la revue est relancée jusqu'à ce qu'elle soit verte.
4. Le commit est créé seulement ensuite.

## Commits : Conventional Commits

Format obligatoire ([conventionalcommits.org](https://www.conventionalcommits.org/fr/)) :

```
<type>(<portée optionnelle>): <description en français, à l'impératif, sans majuscule ni point final>

<corps optionnel en français>

<pied optionnel : BREAKING CHANGE: …, Refs: #12>
```

- Types : `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.
- Portées usuelles : `motors`, `servo`, `ultrasonic`, `line-tracking`, `camera`, `core`, `config`, `docs`.
- Un commit = un changement logique. Rupture de compatibilité : `!` après le type et pied `BREAKING CHANGE:`.
- Exemple : `feat(ultrasonic): ajoute la mesure de distance filtrée par médiane`

## Agents

- `rust-senior-developer` (`.claude/agents/rust-senior-developer.md`) : implémentation, tests, revue de code Rust.
- `software-architect` (`.claude/agents/software-architect.md`) : découpage, traits/ports, choix des patterns, ADR, diagrammes Mermaid.
