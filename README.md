<p align="center">
  <img src="docs/assets/logo/terrarover-banner.svg" alt="TerraRover — rover d'exploration et de surveillance en Rust" width="100%">
</p>

# TerraRover

Voiture robot 4 roues motrices (kit Freenove « 4WD Smart Car Board for Raspberry Pi ») pilotée
par un Raspberry Pi 3 ou Zero 2 W, écrite en Rust. Les règles du projet sont dans
[`CLAUDE.md`](CLAUDE.md) ; la documentation (architecture, patterns, matériel, protocole, ADR)
est dans [`docs/`](docs/README.md).

| Crate | Rôle |
|---|---|
| `terrarover-core` | Domaine sans E/S : unités, ports, machine d'états, modes de conduite, sûreté |
| `terrarover-hardware` | Adaptateurs Linux (PCA9685, ADS7830, GPIO, SPI, `rpicam-vid`) |
| `terrarover-sim` | Adaptateurs simulés et monde 2D, pour les tests et la simulation |
| `terrarover-remote` | Protocole TCP du client Freenove (commandes port 5000, vidéo port 8000), serveur HTTPS du client navigateur |
| `terrarover-trp` | Protocole TRP du client navigateur, sans E/S (partagé par le rover et le navigateur) |
| `terrarover-pilot-web` | Client navigateur : sessions TRP compilées en WebAssembly et page de pilotage (`www/`) |
| `terrarover` | Exécutable : configuration, threads, signaux, sous-commandes `run` et `stop` |

## Vérifications

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets -- -D warnings
cargo test --all
cargo test --all --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --all-features
scripts/test-install.sh   # scripts de déploiement : bash -n, shellcheck, tests sans Pi
```

La simulation n'est pas compilée par défaut dans l'exécutable (feature `sim` du paquet
`terrarover`, ADR 0002) : `cargo test --all` n'exécute donc pas les tests qui lancent le runtime
simulé (`crates/terrarover/tests/runtime_sim.rs`, `runtime_trp.rs`, `pilot_client.rs`, test
`simulation` de `tests/cli.rs`).
**`cargo test --all --all-features` est obligatoire** avant toute revue ; les deux variantes
doivent passer.

## Lancer en simulation (PC)

```sh
cargo run -p terrarover --features sim -- run --sim --config config/sim.toml
```

Le binaire complet tourne avec les adaptateurs simulés (pièce de 4 m × 4 m, ligne au sol,
source lumineuse, caméra synthétique) ; Ctrl+C l'arrête proprement. Le client Freenove
(`Code/Client/Main.py` du kit) se connecte à `127.0.0.1` (ports 5000 et 8000). Sans
`--config`, `run --sim` prend les valeurs par défaut, mais n'écoute que sur `127.0.0.1` ; pour
piloter la simulation depuis une autre machine, fournir une configuration avec
`remote.command_address` / `remote.video_address` explicites. Un exécutable compilé sans
`--features sim` refuse `run --sim` avec un message d'erreur.

### Page de pilotage du navigateur

La page servie par le rover en HTTPS (`[trp]`, ADR 0015) est compilée en WebAssembly puis
intégrée à l'exécutable. Une fois pour toutes :

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <X.Y.Z>  # version de wasm-bindgen dans Cargo.lock
                                                 # (scripts/build-pilot-web.sh l'affiche)
```

Puis, avant de compiler `terrarover`, et à chaque modification du client :

```sh
scripts/build-pilot-web.sh       # écrit crates/terrarover-pilot-web/pkg/ (ignoré par git)
```

Sans cette étape, l'exécutable compile quand même et sert une page provisoire qui l'indique
(`scripts/package.sh` l'exécute de lui-même et refuse une archive sans la page). Clé, certificat
et utilisation de la page : [docs/deploiement.md § 2 bis](docs/deploiement.md).

### Bannière, version et couleurs

Dans un terminal, `terrarover run` commence par afficher sur la sortie d'erreur la bannière du
projet : le rover et le nom TERRAROVER en grandes lettres, aux couleurs du logo (« Terra » en
vert, « Rover » en orange), avant le démarrage des threads et sans aucune temporisation :

```text
       .-"""-.          ████ ████ ███  ███   ██   ███   ██  █  █ ████ ███
      / .-"-. \          ██  █    █  █ █  █ █  █  █  █ █  █ █  █ █    █  █
         (o)             ██  ███  ███  ███  ████  ███  █  █ ▐▌▐▌ ███  ███
    ______|______        ██  █    █ █  █ █  █  █  █ █  █  █  ██  █    █ █
   [|  o     o  |]       ██  ████ █  █ █  █ █  █  █  █  ██   ▐▌  ████ █  █
   (O)---------(O)      Exploration and surveillance rover in Rust
                        v0.1.0 (520f762) · simulation
```

- La ligne de version donne la version du paquet, le commit court (fourni à la compilation par
  `crates/terrarover/build.rs` via `git rev-parse --short HEAD` ; absent si `git` ou le dépôt ne
  sont pas disponibles, par exemple dans le conteneur `cross`) et le mode (`hardware` ou
  `simulation`).
- Hors terminal (journal systemd, tube, fichier), pas d'art ASCII : un seul message de journal
  `TerraRover v0.1.0 (520f762) starting (hardware)`. Même chose avec `run --no-banner`.
- `NO_COLOR` (non vide, cf. [no-color.org](https://no-color.org)) ou `TERM=dumb` : bannière et
  journaux sans couleur.
- `terrarover --help` commence par la même bannière (sans le mode) ; `terrarover --version`
  (`-V`) n'affiche que `terrarover 0.1.0 (520f762)`. `terrarover stop` n'affiche jamais de
  bannière.

## Lancer sur le Raspberry Pi

Prérequis : sur le PC, Docker et [`cross`](https://github.com/cross-rs/cross) (ADR 0006) ; sur le
Pi, Raspberry Pi OS 64 bits (Bookworm) avec SSH. Procédure complète, mise à jour, désinstallation
et dépannage : [docs/deploiement.md](docs/deploiement.md).

```sh
# Première installation : compile, copie, installe le service, active I²C/SPI et
# désactive la console série (GPIO14) ; redémarrage du Pi nécessaire.
scripts/deploy.sh --setup-interfaces pi@rover.local
# Sur le Pi : régler hardware.board.pcb_version ("V1" ou "V2", imprimée sur la carte).
sudoedit /etc/terrarover/terrarover.toml && sudo reboot

# Mises à jour : la configuration existante n'est jamais écrasée.
scripts/deploy.sh pi@rover.local
```

Le binaire est compilé **sans** la feature `sim`. L'unité systemd
([`deploy/terrarover.service`](deploy/terrarover.service)) exécute `terrarover stop` (coupure
de toutes les sorties du PCA9685) avant le démarrage et après tout arrêt. Premier essai **roues
levées**. Les scripts se testent sans Pi : `scripts/test-install.sh`.

Installation manuelle sans les scripts (résumé) : `cross build --release --target
aarch64-unknown-linux-gnu -p terrarover`, copier le binaire dans `/usr/local/bin/`, créer
`/etc/terrarover/terrarover.toml` à partir de
[`config/terrarover.example.toml`](config/terrarover.example.toml), créer l'utilisateur
(`sudo useradd -r -s /usr/sbin/nologin -U -G i2c,gpio,spi,video terrarover`), installer l'unité
dans `/etc/systemd/system/` puis `sudo systemctl enable --now terrarover`.

Journalisation : `log.level` dans la configuration, ou `RUST_LOG` (prioritaire), sur la sortie
d'erreur (journal systemd).

**Sécurité** : le protocole Freenove n'a aucune authentification ; n'exposer les ports 5000 et
8000 que sur un réseau de confiance ([docs/protocole-freenove.md](docs/protocole-freenove.md)).
Le client navigateur (protocole TRP, [docs/protocole-trp.md](docs/protocole-trp.md)) est
authentifié et chiffré ; quand il suffit, désactiver Freenove (`remote.enabled = false`).
