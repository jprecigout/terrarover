# ADR 0004 — Accès matériel : `linux-embedded-hal` + `gpiocdev`, pilotes de puces génériques `embedded-hal`

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

`terrarover-hardware` doit parler à : un bus I²C (PCA9685 `0x40`, ADS7830 `0x48`), des GPIO
(HC-SR04, 3 capteurs IR, buzzer), un bus SPI (WS2812). Contraintes :

- `CLAUDE.md` : s'appuyer sur `embedded-hal` quand il couvre le besoin ; ne pas dépendre d'une
  carte précise (Pi 3 et Zero 2 W aujourd'hui, autre SBC demain).
- Le HC-SR04 exige de mesurer une impulsion echo de 150 µs à ~17,5 ms avec une précision de
  l'ordre de 10 µs (≈ 2 mm) ; une scrutation en espace utilisateur est sensible à l'ordonnanceur.
- Les pilotes de puces doivent être testables sur PC.
- L'interface sysfs GPIO est obsolète dans le noyau Linux.

## Décision

1. **Pilotes de puces génériques** sur `embedded_hal::i2c::I2c` (embedded-hal 1.x) dans
   `terrarover_hardware::chips` : `Pca9685<I2C>` et `Ads7830<I2C>`. Testés avec
   `embedded-hal-mock`. Pour le PCA9685, le crate `pwm-pca9685` 1.0 a été évalué : il prend en
   charge embedded-hal 1.x mais n'est pas retenu, car les adaptateurs doivent maîtriser les octets
   émis (écriture contiguë des seuls canaux moteurs modifiés, second handle sans reconfiguration
   pour la coupure globale `ALL_LED_OFF`) et les tester octet par octet : pilote maison
   (`chips::pca9685`, ≈ 100 lignes). Aucun crate maintenu n'est connu pour l'ADS7830 : pilote
   maison (≈ 50 lignes), une transaction I²C (écriture, start répété, lecture) par conversion.
2. **I²C et SPI** : `linux-embedded-hal` (`I2cdev` sur `/dev/i2c-1`, `SpidevDevice` sur
   `/dev/spidev0.0`), qui implémente les traits embedded-hal 1.x.
3. **Partage du bus I²C** : `terrarover_hardware::bus::SharedI2c`, mandataire (pattern Proxy)
   possédé `Arc<Mutex<Bus>>` qui implémente `embedded_hal::i2c::I2c` et tient le verrou le temps
   d'une transaction ; chaque adaptateur du chemin normal en reçoit un clone (`Send`, `'static`).
   `embedded-hal-bus` 0.3.0 (dernière version) n'offre pour l'I²C que des périphériques
   empruntés (`MutexDevice<'a>`…), qui ne pourraient pas entrer dans un `Box<dyn Port>` déplacé
   vers le thread de contrôle sans fuite mémoire volontaire, et un `RcDevice` non `Send` : il
   n'est pas utilisé. L'arrêt d'urgence ouvre **son propre** descripteur `/dev/i2c-1`
   (ADR 0007), hors `SharedI2c`.
4. **GPIO** : `gpiocdev` (interface caractère `/dev/gpiochipN`, uAPI v2) pour toutes les
   lignes ; le HC-SR04 utilise les **événements de front horodatés par le noyau** pour mesurer
   l'impulsion echo, avec un timeout dérivé de la portée maximale.
5. Les chemins (`/dev/...`) et numéros de lignes viennent de la configuration ; rien n'est codé
   en dur pour une carte.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| `rppal` (GPIO/I²C/SPI/PWM pour Raspberry Pi, avec implémentations embedded-hal) | Spécifique au Raspberry Pi (contraire à l'indépendance de carte) ; son état de maintenance est à surveiller. Reste un repli possible : les pilotes de puces étant génériques, la substitution ne toucherait que le builder. |
| `embedded-hal-bus` (`MutexDevice<'static>` sur un `Mutex` fuité par `Box::leak`) | Fuite volontaire ; aucun `ArcMutexDevice` I²C dans la version 0.3.0. |
| `linux-embedded-hal` avec `CdevPin` (`gpio-cdev`, uAPI v1) pour les GPIO | uAPI v1 dépréciée ; pas d'horodatage d'événements aussi pratique que `gpiocdev` pour l'écho ultrason. |
| sysfs GPIO (`sysfs_gpio`) | Interface obsolète, lente, sans horodatage. |
| Mesure ultrason par scrutation active (style `gpiozero`) | Occupe un cœur pendant la mesure et dépend de l'ordonnanceur ; précision dégradée sous charge (caméra, réseau). |
| Pilotes non génériques directement sur `i2cdev` | Non testables sur PC sans matériel. |

## Conséquences

- ✅ Les pilotes de puces se testent octet par octet sur PC.
- ✅ Indépendance vis-à-vis du modèle de Raspberry Pi : seule la configuration change
  (sur Pi 5, par exemple, le contrôleur GPIO est un autre `gpiochip`).
- ✅ Mesure ultrason précise sans attente active.
- ✅ Un seul mutex par bus, une transaction à la fois : les conversions de l'ADS7830 (une
  transaction chacune) ne peuvent pas être entrelacées avec une écriture du PCA9685.
- ⚠️ Deux bibliothèques (`linux-embedded-hal`, `gpiocdev`) au lieu d'une ; elles sont confinées
  à `terrarover-hardware`, derrière la feature `linux` (par défaut).
- ⚠️ `SharedI2c` est du code maison (≈ 30 lignes, testé) à maintenir à la place d'une
  dépendance.
- ⚠️ Requiert un noyau ≥ 5.10 (uAPI GPIO v2) : satisfait par Raspberry Pi OS Bookworm (à vérifier
  sur l'image installée).
- Versions fixées dans `[workspace.dependencies]` : `embedded-hal` 1.0.0, `linux-embedded-hal`
  0.5.0 (features `i2c`, `spi` seulement : ni `serialport` ni `libudev`), `gpiocdev` 0.8.0,
  `rustix` 1.1 (`process`), `embedded-hal-mock` 0.11.1 (tests).
