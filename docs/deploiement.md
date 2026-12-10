# Déploiement sur le Raspberry Pi

Ce document décrit la mise en place de TerraRover sur le Pi avec les scripts du dépôt : compilation
croisée et archive sur le PC, copie par `scp`, installation en service systemd (ADR 0006). Le
matériel et la configuration du système (I²C, SPI, console série) sont décrits dans
[materiel.md](materiel.md), qui fait foi.

| Script | Où | Rôle |
|---|---|---|
| [`scripts/build-pilot-web.sh`](../scripts/build-pilot-web.sh) | PC | Page de pilotage du navigateur (WebAssembly), intégrée ensuite au binaire ; lancé par `package.sh` |
| [`scripts/package.sh`](../scripts/package.sh) | PC | Page de pilotage, `cross build` (sans la feature `sim`) puis archive `dist/terrarover-<version>-aarch64.tar.gz` et sa somme SHA-256 |
| [`scripts/deploy.sh`](../scripts/deploy.sh) | PC | Archive, copie sur le Pi, vérification de la somme, `sudo ./install.sh` |
| [`deploy/install.sh`](../deploy/install.sh) | Pi (root) | Installation et mise à jour idempotentes |
| [`deploy/uninstall.sh`](../deploy/uninstall.sh) | Pi (root) | Désinstallation (`--purge` pour tout retirer) |
| [`scripts/test-install.sh`](../scripts/test-install.sh) | PC | Tests des scripts, sans Pi ni root |

## 1. Prérequis

**PC** (Linux ; macOS possible pour `package.sh` et `deploy.sh`) :

- Rust stable et `cargo` ;
- Docker (ou Podman) et [`cross`](https://github.com/cross-rs/cross) :
  `cargo install cross --git https://github.com/cross-rs/cross` ;
- pour la page de pilotage du navigateur (intégrée au binaire, § 2 bis) : la cible WebAssembly
  et l'outil `wasm-bindgen` **à la version exacte** de la dépendance `wasm-bindgen` de
  `Cargo.lock` (le script le vérifie et donne la commande) :
  `rustup target add wasm32-unknown-unknown` et
  `cargo install wasm-bindgen-cli --version <version de wasm-bindgen dans Cargo.lock>` (le
  script affiche la commande exacte) ; `wasm-opt` (paquet `binaryen`) est
  facultatif et réduit la taille du module ;
- un client OpenSSH (`ssh`, `scp`) ; une clé SSH installée sur le Pi (`ssh-copy-id pi@rover.local`)
  évite de saisir le mot de passe à chaque connexion.

**Pi** :

- Raspberry Pi 3 ou Zero 2 W sous **Raspberry Pi OS 64 bits (Bookworm)** : `uname -m` doit
  afficher `aarch64` (le binaire est compilé pour `aarch64-unknown-linux-gnu`, ADR 0006) ;
- un utilisateur avec `sudo` et SSH activé ;
- I²C et SPI activés, console série désactivée (GPIO14 est partagé avec le capteur IR gauche,
  [materiel.md § 6](materiel.md)) : `--setup-interfaces` s'en charge ;
- `rpicam-apps` (ou `rpicam-apps-lite`) pour la caméra (ADR 0005) :
  `sudo apt install rpicam-apps`. Le script d'installation ne fait que vérifier sa présence.

## 2. Première installation

```sh
# Depuis la racine du dépôt, sur le PC.
scripts/deploy.sh --setup-interfaces pi@rover.local
# Sur le Pi : vérifier la configuration, puis redémarrer.
ssh pi@rover.local
sudoedit /etc/terrarover/terrarover.toml   # hardware.board.pcb_version = "V1" ou "V2"
sudo reboot
```

- `--setup-interfaces` exécute `raspi-config nonint do_i2c 0`, `do_spi 0` et désactive la
  console série et l'UART (`do_serial_cons 1` et `do_serial_hw 1` sur Bookworm, `do_serial 1`
  sur les versions antérieures). Un redémarrage est nécessaire : le service est activé mais pas
  démarré, il démarrera au boot.
- Sans `--setup-interfaces`, `install.sh` vérifie seulement la présence de `/dev/i2c-1`,
  `/dev/spidev0.0`, `/dev/gpiochip0` et l'absence de console série dans `/proc/cmdline`, et
  avertit en cas de problème. Les chemins vérifiés sont ceux de la configuration par défaut.
- À la première installation, `/etc/terrarover/terrarover.toml` est créé à partir de l'exemple
  et **le service n'est pas démarré** : `hardware.board.pcb_version` dépend de la carte et doit
  être vérifiée d'abord. Ensuite : `sudo systemctl start terrarover`. Le service est toutefois
  activé : il démarre au prochain redémarrage du Pi, d'où la vérification à faire avant.
- Premier essai conseillé **roues levées** : `sudo systemctl start terrarover`, piloter avec le
  client Freenove, puis `sudo systemctl stop terrarover` (`ExecStopPost` coupe les moteurs).

Déroulé de `scripts/deploy.sh` :

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Développeur
    participant PC as PC (scripts/)
    participant Pi as Raspberry Pi
    participant SD as systemd

    Dev->>PC: scripts/deploy.sh [options] pi@rover.local
    PC->>PC: package.sh : cross build --release (aarch64, sans sim)
    PC->>PC: contrôle ELF aarch64, archive tar.gz + .sha256
    PC->>Pi: scp archive et somme (répertoire personnel)
    PC->>Pi: ssh -t : mktemp -d, déplace les fichiers
    Pi->>Pi: sha256sum -c (échec : arrêt, rien n'est installé)
    Pi->>Pi: tar -xzf, sudo ./install.sh [options]
    Pi->>Pi: contrôles : aarch64, systemd, groupes, /dev, console série, rpicam-vid
    Pi->>Pi: crée l'utilisateur terrarover (nologin) si absent
    opt unité déjà installée (mise à jour)
        Pi->>SD: systemctl stop terrarover (échec : arrêt, rien n'est remplacé)
        SD->>Pi: ExecStopPost : terrarover stop (moteurs coupés)
    end
    Pi->>Pi: binaire, unité, VERSION, uninstall.sh (configuration jamais écrasée), sync
    Pi->>SD: daemon-reload, enable
    alt configuration existante, sans --no-start ni --setup-interfaces
        Pi->>SD: systemctl restart terrarover
    else première installation, --no-start ou --setup-interfaces
        Pi-->>Dev: service activé, non démarré (redémarrage ou start manuel)
    end
    Pi->>Pi: suppression du répertoire temporaire
    Pi-->>Dev: systemctl status, avertissements, commande journalctl
```

Options de `scripts/deploy.sh` :

| Option | Effet |
|---|---|
| `--no-build` | Réutilise le dernier binaire compilé (`target/aarch64-unknown-linux-gnu/release/terrarover`, ou `$CARGO_TARGET_DIR`) |
| `--binary CHEMIN` | Déploie ce binaire (doit être un exécutable ELF aarch64 ; implique `--no-build`) |
| `--output-dir DIR` | Répertoire local de l'archive (défaut : `dist/`) |
| `--setup-interfaces` | Transmise à `install.sh` |
| `--no-start` | Transmise à `install.sh` : installe et active sans (re)démarrer |
| `--dry-run` | Transmise à `install.sh` : affiche les actions sur le Pi sans les exécuter (l'archive est tout de même copiée) |

## 2 bis. Client navigateur (protocole TRP, ADR 0015)

Le rover peut être piloté depuis un navigateur (PC ou téléphone) par HTTPS, avec une clé partagée.
Désactivé par défaut (`[trp] enabled = false`), il demande une préparation unique : une clé, un
certificat, et l'autorité de certification installée sur chaque appareil. Description du
protocole : [protocole-trp.md](protocole-trp.md).

### Clé partagée

```sh
# Sur le Pi.
sudo terrarover keygen --output /etc/terrarover/trp.key
sudo chown terrarover:terrarover /etc/terrarover/trp.key   # mode 600 déjà posé
sudo cat /etc/terrarover/trp.key                           # à coller dans le navigateur
```

- `keygen` refuse d'écraser un fichier existant ; `--force` pour changer la clé (puis la saisir de
  nouveau dans chaque navigateur et redémarrer le service).
- Le rover **refuse de démarrer** si la clé ou la clé privée TLS est lisible par d'autres comptes
  que son propriétaire, ou si leur dossier est modifiable par d'autres comptes : le message
  indique la commande à lancer (`chmod 600`, `chmod go-w`).
- Pour donner la clé à un téléphone, la recopier à la main ou par un gestionnaire de mots de
  passe ; ne pas l'envoyer par courriel ni par une messagerie non chiffrée. Le navigateur peut la
  retenir (« Se souvenir sur cet appareil »).

### Certificat (`mkcert`)

Sur le PC (pas sur le Pi : la clé de l'autorité de certification ne doit pas quitter le PC) :

```sh
mkcert -install                                   # crée l'autorité locale, l'installe sur le PC
mkcert -cert-file cert.pem -key-file key.pem rover.local 192.168.1.42   # nom et IP du rover
scp cert.pem key.pem pi@rover.local:/tmp/
ssh pi@rover.local 'sudo install -d -m 755 /etc/terrarover/tls &&
  sudo install -m 644 -o root -g root /tmp/cert.pem /etc/terrarover/tls/cert.pem &&
  sudo install -m 600 -o terrarover -g terrarover /tmp/key.pem /etc/terrarover/tls/key.pem &&
  rm /tmp/cert.pem /tmp/key.pem'
rm key.pem                                        # la clé privée ne reste que sur le rover
```

Le nom (`rover.local` ici) et l'adresse IP doivent être ceux du Pi, tels qu'ils seront tapés dans
l'URL ; `rover.local` est le nom utilisé dans tout ce document (l'ADR 0015 parle de
`terrarover.local` à titre d'exemple).

- **Chaque appareil** qui pilote doit faire confiance à l'autorité : `mkcert -CAROOT` donne le
  dossier de `rootCA.pem` à copier. Android : *Paramètres › Sécurité › Chiffrement et
  identifiants › Installer un certificat › Certificat CA*. iOS : ouvrir le fichier, installer le
  profil, puis l'**activer** dans *Réglages › Général › Informations › Réglages des certificats*.
- Sans l'autorité, le navigateur affiche un avertissement. Le passer reste possible, mais la page
  de pilotage n'est alors plus garantie intègre (ADR 0015 § 2) : ne pas saisir la clé dans ces
  conditions.

### Activation

```sh
sudoedit /etc/terrarover/terrarover.toml   # [trp] enabled = true
sudo systemctl restart terrarover
journalctl -u terrarover -b | grep "web server listening"
```

Puis ouvrir `https://rover.local:8443/` (ou l'adresse IP du rover) dans le navigateur. Tant qu'un
navigateur pilote, puis `resume_delay` (30 s) après, le client Freenove est refusé.

La page est intégrée au binaire par `scripts/package.sh` (qui lance `scripts/build-pilot-web.sh`
avant `cross` et refuse de produire une archive sans elle). Un binaire compilé à la main sans
cette étape sert une page provisoire et le journalise au démarrage (`pilot page not embedded`).

### Utilisation de la page

```mermaid
stateDiagram-v2
    [*] --> Clé : pas de clé enregistrée
    [*] --> Connexion : clé enregistrée
    Clé --> Connexion : « Se connecter »
    Connexion --> Connecté : session ouverte
    Connexion --> Clé : échec, clé jamais acceptée (clé, certificat, rover injoignable)
    Connexion --> LienPerdu : échec après un pilotage réussi
    Connexion --> Occupé : un autre appareil pilote
    Occupé --> Connexion : « Prendre la main »
    Connecté --> LienPerdu : plus de réponse pendant 1 s
    LienPerdu --> Connexion : nouvel essai (1 s, puis jusqu'à 10 s)
    Connecté --> Occupé : un autre appareil a pris la main
    Connecté --> Pause : page masquée (Stop, fin de session)
    Pause --> Connexion : page de nouveau visible (sans prendre la main)
```

- **Clé** : coller le contenu de `trp.key` ; « Se souvenir sur cet appareil » la garde dans le
  navigateur (seulement après une connexion réussie). « Oublier la clé enregistrée » l'efface.
  Après un échec de connexion, la page ne réessaie pas d'elle-même : le rover impose une attente
  croissante (1 s à 30 s) à une adresse qui échoue.
- **Conduite** : clavier (ZQSD ou WASD selon la disposition — ce sont les mêmes touches
  physiques —, ou flèches), manette (stick gauche) ou joystick tactile ; « Puissance max »
  borne la vitesse. Tant qu'une commande est tenue, la page la répète 10 fois par seconde ; si
  la page se fige, le rover s'arrête seul en 0,3 s.
- **Commandes au repos d'abord** : après l'ouverture d'une session, un Stop, un arrêt d'urgence,
  un mode autonome ou un arrêt décidé par le rover (sûreté, batterie), la conduite ne reprend qu'après avoir relâché les commandes. Une touche
  restée enfoncée pendant une reconnexion ne relance donc pas le rover. Même règle quand la page
  s'est figée plus de 0,3 s : le rover s'est arrêté, il faut relâcher puis repartir.
- **Arrêt d'urgence** : bouton rouge toujours visible en bas de l'écran, touche Échap, bouton Y
  de la manette ; « Reprendre » sort de l'arrêt si sa cause a disparu. Espace ou bouton B :
  Stop.
- **Page masquée** (autre onglet, écran verrouillé) : la page envoie Stop, ferme ses sessions et
  se reconnecte quand elle redevient visible ; si un autre appareil a pris le pilotage entre-temps,
  elle affiche « Occupé » au lieu de le lui retirer.
- **Lien perdu** : la page réessaie (1 s, puis jusqu'à 10 s). Pendant les deux premières secondes,
  elle remplace sa propre session restée ouverte sur le rover ; au-delà, elle ne prend pas la main
  à un autre appareil sans « Prendre la main ».
- **Plusieurs appareils** : un seul pilote à la fois. Un second appareil voit « Un autre
  appareil pilote déjà le rover » et peut « Prendre la main » ; le premier voit alors qu'il a été
  remplacé.
- **Vidéo** : ouverte après la session de pilotage ; « Pas de caméra sur le rover » si le rover
  n'en a pas.

## 3. Installation manuelle de l'archive

Sans `deploy.sh` (par exemple archive copiée par clé USB) :

```sh
scripts/package.sh                       # sur le PC : dist/terrarover-<version>-aarch64.tar.gz
# sur le Pi, dans le répertoire de l'archive :
sha256sum -c terrarover-<version>-aarch64.tar.gz.sha256
tar -xzf terrarover-<version>-aarch64.tar.gz
sudo ./terrarover-<version>-aarch64/install.sh [--setup-interfaces] [--no-start] [--dry-run]
```

Contenu de l'archive (un seul répertoire `terrarover-<version>-aarch64/`) : `terrarover`,
`terrarover.example.toml`, `terrarover.service`, `install.sh`, `uninstall.sh` et `VERSION`
(version Cargo, commit git suivi de `-dirty` si des fichiers suivis étaient modifiés, cible,
binaire compilé ou réutilisé, date). `package.sh` refuse tout binaire qui n'est pas un ELF
64 bits aarch64 (un binaire du PC copié par erreur avec `--binary`).

Fichiers installés :

| Chemin | Contenu | Mise à jour |
|---|---|---|
| `/usr/local/bin/terrarover` | Exécutable (0755) | Remplacé |
| `/etc/systemd/system/terrarover.service` | Unité systemd (0644) | Remplacé : personnaliser par `sudo systemctl edit terrarover` |
| `/etc/terrarover/terrarover.toml` | Configuration (0644) | **Jamais écrasé** ; créé seulement s'il est absent |
| `/etc/terrarover/terrarover.toml.example` | Exemple de la version installée | Remplacé |
| `/usr/local/share/terrarover/VERSION` | Version et commit installés | Remplacé |
| `/usr/local/share/terrarover/uninstall.sh` | Script de désinstallation | Remplacé |

L'utilisateur système `terrarover` (sans shell ni répertoire personnel) est créé s'il est absent
et ajouté aux groupes `i2c`, `gpio`, `spi` et `video`. Un groupe manquant n'est pas créé (sur
Raspberry Pi OS, ils existent et les règles udev leur donnent l'accès aux périphériques ; un
groupe créé par le script n'aurait pas cet accès) : le script avertit, car systemd refuse de
démarrer une unité dont un groupe de `SupplementaryGroups=` n'existe pas.

Chaque fichier est écrit dans un fichier temporaire du même répertoire puis renommé : aucune
lecture ne voit de fichier à moitié écrit. Un `sync` final écrit les fichiers sur la carte SD
avant le (re)démarrage du service : une coupure d'alimentation brutale ne laisse pas de binaire
vide. Les fichiers installés appartiennent à `root` : l'utilisateur `terrarover` peut lire la
configuration mais pas la modifier.

## 4. Mise à jour

```sh
scripts/deploy.sh pi@rover.local              # recompile et installe
scripts/deploy.sh --no-build pi@rover.local   # réinstalle le dernier binaire compilé
```

`install.sh` est idempotent. Si l'unité est déjà installée, le service est **arrêté avant le
remplacement du binaire**, quel que soit son état (actif, en cours de démarrage ou de
redémarrage automatique) : `ExecStopPost` exécute `terrarover stop` avec l'ancien binaire et
coupe moteurs et servos (ADR 0007, couche 7). Si l'arrêt échoue, le script s'interrompt sans
rien remplacer. La configuration existante est conservée ; comparer avec le nouvel
exemple après une mise à jour :

```sh
diff /etc/terrarover/terrarover.toml /etc/terrarover/terrarover.toml.example
cat /usr/local/share/terrarover/VERSION
```

## 5. Désinstallation

```sh
sudo /usr/local/share/terrarover/uninstall.sh            # garde la configuration et l'utilisateur
sudo /usr/local/share/terrarover/uninstall.sh --purge    # supprime aussi /etc/terrarover et l'utilisateur
sudo /usr/local/share/terrarover/uninstall.sh --dry-run  # affiche les actions sans les exécuter
```

Le service est arrêté (moteurs coupés par `ExecStopPost`) et désactivé **avant** la suppression
du binaire ; si l'arrêt échoue, rien n'est supprimé (le binaire reste nécessaire pour couper les
moteurs). Ensuite l'unité, le binaire et `/usr/local/share/terrarover` sont supprimés et systemd
rechargé. `--purge` supprime aussi l'utilisateur `terrarover` et son groupe.

## 6. Tests des scripts (sans Pi)

```sh
scripts/test-install.sh
```

Le script exécute `bash -n` et `shellcheck` sur tous les scripts (`shellcheck` absent : test
ignoré avec un avertissement ; `pip install shellcheck-py` ou `apt install shellcheck`), puis :

- `package.sh --binary` et `--no-build` (via `CARGO_TARGET_DIR`) avec un faux binaire ELF
  aarch64 : contenu exact de l'archive, droits, `VERSION`, somme SHA-256 ; refus d'un binaire
  x86-64 ;
- `install.sh` et `uninstall.sh` dans un répertoire temporaire (`TERRAROVER_ROOT`) avec de fausses
  commandes système (`systemctl`, `getent`, `useradd`, `usermod`, `userdel`, `raspi-config`,
  `rpicam-vid`, `id`) placées en tête du `PATH`, qui journalisent leurs appels : première
  installation, réinstallation sans toucher à la configuration, mise à jour qui arrête le service
  avant de remplacer le binaire (y compris service inactif ; abandon si l'arrêt échoue),
  `--no-start`, `--dry-run` sans aucune modification, architecture
  refusée, absence de systemd, utilisateur non root, `TERRAROVER_ROOT` sans marqueur refusé,
  groupe manquant, périphériques absents,
  console série active, `rpicam-vid` absent, `--setup-interfaces` (ancienne et nouvelle
  `raspi-config`), désinstallation avec et sans `--purge`, désinstallation interrompue si l'arrêt
  échoue, `--dry-run` de la désinstallation. Les chemins de test contiennent une espace, ce qui
  vérifie la protection des chemins dans les scripts ;
- `deploy.sh` de bout en bout avec de faux `ssh`, `scp` et `sudo` qui exécutent la partie
  « Pi » localement, et refus d'une archive dont la somme ne correspond pas.

Variables réservées aux tests (sans effet si elles ne sont pas définies) :

| Variable | Script | Effet |
|---|---|---|
| `TERRAROVER_ROOT` | `install.sh`, `uninstall.sh` | Préfixe absolu ajouté à tous les chemins de fichiers ; les commandes système (utilisateurs, systemd) restent exécutées, d'où les fausses commandes. Refusée si le répertoire ne contient pas le marqueur `.terrarover-test-root` : une variable héritée par erreur (`sudo -E`, shell root) ne peut pas détourner une vraie installation |
| `TERRAROVER_TEST_ARCH` | `install.sh` | Remplace la sortie de `uname -m` (ignorée sans `TERRAROVER_ROOT`) |

Les tests n'écrivent que dans un répertoire temporaire (`mktemp -d`, supprimé à la fin) et, pour
la partie « Pi » de `deploy.sh`, dans un `/tmp/terrarover-deploy.*` supprimé par le script
distant. Les tests qui visent le vrai système (utilisateur non root, `TERRAROVER_ROOT` refusé)
s'exécutent avec un `PATH` sans aucune commande capable d'écrire (`install`, `mv`, `rm`).

**Non vérifiable sans Pi** : le comportement réel de `raspi-config nonint` (noms des fonctions
`do_serial_cons` / `do_serial_hw` selon la version), les droits effectifs des groupes sur
`/dev/*` (y compris `/dev/dma_heap` et `/dev/media*` pour la caméra, groupe `video`), le
démarrage réel du service sous `ProtectSystem=strict` et l'exécution du binaire compilé par
`cross`.

## 7. Dépannage

| Symptôme | Vérification |
|---|---|
| Le service ne démarre pas | `systemctl status terrarover` puis `journalctl -u terrarover -b` (journal depuis le démarrage) ou `journalctl -u terrarover -f` (en direct). Plus de détails : `log.level = "debug"` dans la configuration, ou `sudo systemctl edit terrarover` avec `Environment=RUST_LOG=debug` |
| `status=216/GROUP` dans le journal | Un groupe de `SupplementaryGroups=` manque : `getent group i2c gpio spi video` |
| Accès refusé à `/dev/i2c-1`, `/dev/spidev0.0` ou `/dev/gpiochip0` | `ls -l /dev/i2c-1 /dev/spidev0.0 /dev/gpiochip0` et `id terrarover` : l'utilisateur doit appartenir aux groupes propriétaires |
| Périphérique absent | `ls /dev/i2c-1 /dev/spidev0.0` ; `grep -E 'i2c_arm|spi' /boot/firmware/config.txt` ([materiel.md § 9](materiel.md)) ; relancer `install.sh --setup-interfaces` puis redémarrer |
| PCA9685 ou ADS7830 introuvable | `sudo apt install i2c-tools` puis `i2cdetect -y 1` : `40` et `48` attendus ([materiel.md § 3](materiel.md)) |
| Capteur IR gauche incohérent | Console série encore active : `cat /proc/cmdline` ne doit contenir ni `console=serial0` ni `console=ttyS0`/`ttyAMA0` ; `enable_uart` absent ou à `0` dans `config.txt` |
| Pas de vidéo | `rpicam-vid --list-cameras` ; installer `rpicam-apps` ; ou `hardware.camera.enabled = false` |
| Moteurs à couper manuellement | `sudo systemctl stop terrarover` ou `sudo -u terrarover terrarover stop --config /etc/terrarover/terrarover.toml` |
| `deploy.sh` : `sha256sum: WARNING: 1 computed checksum did NOT match` | Copie corrompue : relancer `deploy.sh --no-build` |
| `install.sh` : `unsupported architecture 'armv7l'` | Raspberry Pi OS 32 bits : réinstaller la version 64 bits |
| `[trp] psk_file … readable by other accounts` au démarrage | `sudo chmod 600 /etc/terrarover/trp.key` (idem pour `tls/key.pem`), propriétaire `terrarover` |
| `[trp] psk_file: cannot read secret file … Permission denied` | Clé créée par `sudo terrarover keygen` mais pas donnée au service : `sudo chown terrarover:terrarover /etc/terrarover/trp.key` |
| `[trp] psk_file: cannot read secret file … No such file` | Clé absente : `sudo terrarover keygen --output /etc/terrarover/trp.key` (§ 2 bis) |
| `[trp.web] key_file: …` ou `[trp.web] cert_file: …` | Certificat ou clé TLS absent, illisible par `terrarover` ou trop ouvert : § 2 bis (`install -m 600 -o terrarover`) |
| `[trp.web] TLS: …` | Fichier PEM invalide, ou clé et certificat qui ne vont pas ensemble : refaire `mkcert` |
| `… can be modified by other accounts` | Dossier d'un secret modifiable par le groupe ou les autres : `sudo chmod go-w /etc/terrarover /etc/terrarover/tls` |
| Le navigateur affiche un avertissement de certificat | Autorité `mkcert` non installée (ou pas activée sur iOS) sur l'appareil ; certificat sans le nom ou l'IP utilisés dans l'URL |
| Le navigateur se connecte puis est refusé au bout de quelques secondes | Mauvaise clé : l'adresse doit ensuite attendre (1 s doublée jusqu'à 30 s) ; vérifier la clé copiée (`sudo cat /etc/terrarover/trp.key`) |
| Le client Freenove est refusé | Une session navigateur est ouverte, ou fermée depuis moins de `remote.resume_delay` (30 s) |
