# ADR 0006 — Compilation croisée `aarch64-unknown-linux-gnu` avec `cross`

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

`CLAUDE.md` fixe la cible `aarch64-unknown-linux-gnu` (Raspberry Pi OS 64 bits sur Pi 3 ou
Zero 2 W). Compiler sur le Zero 2 W est impraticable : 512 Mo de RAM ne suffisent pas à l'édition
de liens d'un binaire Rust optimisé (échec ou swap massif) et la compilation prendrait des dizaines
de minutes. Le binaire doit fonctionner avec la glibc de la cible.

## Décision

- Compiler sur PC avec **`cross`** (`cross build --release --target aarch64-unknown-linux-gnu -p terrarover`),
  configuré par `Cross.toml` à la racine.
- Grâce aux ADR 0004 et 0005, aucune bibliothèque C native de la cible n'est requise
  (`i2c-dev`, `spidev`, `gpiocdev` passent par des appels système ; la caméra est un processus
  externe) : l'image Docker standard de `cross` suffit.
- Profil `release` : `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = true`,
  **`panic = "unwind"`** (obligatoire pour la chaîne d'arrêt sûr, ADR 0007).
- Déploiement : copie du binaire et de la configuration (`scp`/`rsync`) puis unité systemd
  `deploy/terrarover.service`.
- CI : `fmt`, `clippy`, `test` natifs sur x86_64 pour tout le workspace ; une étape de
  compilation croisée vérifie que `terrarover` se construit pour `aarch64`.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Compilation native sur le Pi | Mémoire insuffisante sur Zero 2 W, très lente sur Pi 3. |
| Chaîne GNU croisée installée à la main (`gcc-aarch64-linux-gnu` + `linker` dans `.cargo/config.toml`) | Dépend de la machine du développeur, glibc de l'hôte potentiellement plus récente que celle de la cible. |
| `cargo-zigbuild` | Viable (pas de Docker, choix de la version de glibc) ; écarté pour s'aligner sur l'outil le plus répandu dans l'écosystème. Repli possible sans changement de code. |
| Cible musl (`aarch64-unknown-linux-musl`, binaire statique) | Contraire à la cible fixée par `CLAUDE.md` ; allocateur musl plus lent. |
| Système 32 bits (`armv7`) pour économiser la RAM | Contraire à `CLAUDE.md` ; le gain mémoire ne justifie pas deux cibles. |

## Conséquences

- ✅ Builds reproductibles, indépendants de la machine du développeur.
- ✅ Glibc de l'image `cross` plus ancienne que celle de Bookworm : binaire compatible.
- ⚠️ Docker ou Podman requis sur le poste de développement et en CI.
- ⚠️ Toute future dépendance à une bibliothèque C de la cible (ex. `libcamera-rs`) exigera une
  image `cross` personnalisée et un nouvel ADR.
