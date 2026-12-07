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
| `terrarover-remote` | Protocole TCP du client Freenove (commandes port 5000, vidéo port 8000) |
| `terrarover` | Exécutable : configuration, threads, signaux, sous-commandes `run` et `stop` |

## Vérifications

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets -- -D warnings
cargo test --all
cargo test --all --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --all-features
```

La simulation n'est pas compilée par défaut dans l'exécutable (feature `sim` du paquet
`terrarover`, ADR 0002) : `cargo test --all` n'exécute donc pas les tests qui lancent le runtime
simulé (`crates/terrarover/tests/runtime_sim.rs`, test `simulation` de `tests/cli.rs`).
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

## Lancer sur le Raspberry Pi

1. Compiler sur le PC (ADR 0006), **sans** la feature `sim` (la simulation n'est pas embarquée
   dans l'exécutable du Pi) :
   `cross build --release --target aarch64-unknown-linux-gnu -p terrarover`.
2. Copier `target/aarch64-unknown-linux-gnu/release/terrarover` sur le Pi
   (`/usr/local/bin/terrarover`).
3. Créer `/etc/terrarover/terrarover.toml` à partir de
   [`config/terrarover.example.toml`](config/terrarover.example.toml) : seule
   `hardware.board.pcb_version` est obligatoire (`"V1"` ou `"V2"`, imprimée sur la carte).
4. Essai manuel, **roues levées** : `terrarover run --config /etc/terrarover/terrarover.toml`,
   puis `terrarover stop --config /etc/terrarover/terrarover.toml` (coupe toutes les sorties
   du PCA9685).
5. Service : créer l'utilisateur
   (`sudo useradd -r -s /usr/sbin/nologin -G i2c,gpio,spi,video terrarover`), installer
   [`deploy/terrarover.service`](deploy/terrarover.service) dans `/etc/systemd/system/`, puis
   `sudo systemctl enable --now terrarover`. L'unité exécute `terrarover stop` avant le
   démarrage et après tout arrêt.

Journalisation : `log.level` dans la configuration, ou `RUST_LOG` (prioritaire), sur la sortie
d'erreur (journal systemd).

**Sécurité** : le protocole Freenove n'a aucune authentification ; n'exposer les ports 5000 et
8000 que sur un réseau de confiance ([docs/protocole-freenove.md](docs/protocole-freenove.md)).
