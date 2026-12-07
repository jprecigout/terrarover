# Matériel de TerraRover

Ce document fait foi pour tout ce qui touche au brochage, aux adresses et aux constantes
électriques. Le code (`terrarover-hardware`, fichiers de configuration) doit s'y conformer.

> **Statut des valeurs** : sauf mention contraire, chaque valeur de ce document a pour
> **source : code de référence Freenove (FNK0043, `Code/Server/*.py`), à confirmer sur la carte
> (`i2cdetect -y 1`, version du PCB)**. Une valeur confirmée sur le rover réel est marquée
> **✔ confirmé** avec la date et la méthode. Aucune valeur n'est encore confirmée.

## 1. Inventaire

| Élément | Référence | Interface | Rôle |
|---|---|---|---|
| Carte de calcul | Raspberry Pi 3 ou Raspberry Pi Zero 2 W (SoC BCM2837/RP3A0, 4 × Cortex-A53, `aarch64`) | — | Exécute `terrarover` |
| Carte d'extension | Freenove « 4WD Smart Car Board for Raspberry Pi » (PCB v1 ou v2) | GPIO 40 broches | Distribution de l'alimentation, ponts en H, PCA9685, ADS7830 |
| Carte de connexion | Freenove (« Connect board » v1 ou v2) | — | Détermine le pilotage des LED (voir § 7) |
| Contrôleur PWM | PCA9685, 16 canaux, 12 bits | I²C | Moteurs (canaux 0–7) **et** servos (canaux 8–15) |
| CAN | ADS7830, 8 bits, 8 voies | I²C | Photorésistances, tension batterie |
| Moteurs | 4 × moteur DC à réduction | via ponts en H commandés par le PCA9685 | Propulsion 4WD (direction par patinage, « skid steer ») |
| Servos | 2 × servo de modélisme (pan, tilt) | PCA9685 | Orientation de la tête capteur/caméra |
| Télémètre | HC-SR04 (ultrasons) | GPIO | Distance d'obstacle, portée configurée 3 m (code Freenove ; la fiche du HC-SR04 annonce 4 m) |
| Suivi de ligne | Module 3 capteurs IR numériques | GPIO | Détection de ligne gauche/centre/droite |
| Photorésistances | 2 cellules (gauche, droite) | ADS7830 | Mode suivi de lumière |
| Buzzer | Buzzer actif | GPIO | Signal sonore |
| LED | 8 × WS2812 (« NeoPixel ») | SPI (connect v2) | Signalisation |
| Caméra | Module caméra Raspberry Pi | CSI | Flux vidéo (400 × 300 par défaut) |
| Batterie | Pack fourni par le kit (type et nombre de cellules **à confirmer**) | — | Alimentation |

Remarque Freenove : le Zero 2 W « peut demander des pièces supplémentaires ». Hypothèse
(**à confirmer**) : nappe caméra adaptée au connecteur CSI 22 broches du Zero, et éventuellement
entretoises ou fixations différentes.

## 2. Câblage logique

```mermaid
flowchart LR
    subgraph PI["Raspberry Pi 3 / Zero 2 W"]
        I2C1["I²C bus 1<br/>SDA GPIO2 · SCL GPIO3"]
        GPIO["GPIO (gpiochip0)"]
        SPI0["SPI0 · CE0<br/>MOSI GPIO10"]
        CSI["Connecteur CSI"]
    end

    subgraph BOARD["Carte 4WD Smart Car"]
        PCA["PCA9685<br/>0x40 · 50 Hz · 12 bits"]
        ADC["ADS7830<br/>0x48 · 8 bits"]
        HB["Ponts en H"]
    end

    I2C1 --> PCA
    I2C1 --> ADC

    PCA -- "ch0–ch7 (2 canaux / moteur)" --> HB
    HB --> MFL["Moteur avant-gauche"]
    HB --> MRL["Moteur arrière-gauche"]
    HB --> MFR["Moteur avant-droit"]
    HB --> MRR["Moteur arrière-droit"]
    PCA -- "ch8 (servo 0)" --> SPAN["Servo pan"]
    PCA -- "ch9 (servo 1)" --> STILT["Servo tilt"]

    ADC -- "voie 0" --> LDRL["Photorésistance gauche"]
    ADC -- "voie 1" --> LDRR["Photorésistance droite"]
    ADC -- "voie 2 (pont diviseur)" --> BAT["Tension batterie"]

    GPIO -- "GPIO27 trigger" --> US["HC-SR04"]
    US -- "GPIO22 echo" --> GPIO
    IRL["IR gauche"] -- "GPIO14 ⚠ UART TX" --> GPIO
    IRC["IR centre"] -- "GPIO15 ⚠ UART RX" --> GPIO
    IRR["IR droite"] -- "GPIO23" --> GPIO
    GPIO -- "GPIO17" --> BUZ["Buzzer"]

    SPI0 -- "flux GRB" --> LED["8 × WS2812"]
    CSI --> CAM["Caméra"]
```

## 3. Bus I²C

| Composant | Adresse | Bus | Remarques |
|---|---|---|---|
| PCA9685 | `0x40` | `/dev/i2c-1` | À la mise sous tension (`MODE1` = `0x11`, bit `ALLCALL` actif), le PCA9685 répond aussi à l'adresse « All Call » `0x70`. L'initialisation Freenove écrit `MODE1` = `0x00`, ce qui désactive `ALLCALL` : `0x70` disparaît alors de `i2cdetect`. |
| ADS7830 | `0x48` | `/dev/i2c-1` | |

Vérification à faire : `sudo i2cdetect -y 1` doit afficher `40`, `48` (et `70` seulement si le
PCA9685 n'a pas encore été initialisé depuis la mise sous tension).

Vitesse du bus : 100 kHz par défaut. Le PCA9685 et l'ADS7830 acceptent 400 kHz d'après leurs
fiches techniques (**à confirmer**) ; passer à `dtparam=i2c_arm_baudrate=400000` réduirait la
durée d'un cycle de commande (voir `architecture.md`, § budget temps).

## 4. PCA9685 : moteurs et servos

### 4.1 Configuration de la puce

| Paramètre | Valeur | Commentaire |
|---|---|---|
| Horloge interne | 25 MHz | |
| Résolution | 12 bits (0–4095) | |
| Fréquence PWM | 50 Hz (période 20 ms) | **Unique pour toute la puce** : imposée par les servos, elle s'applique aussi aux moteurs. |
| Prescaler | `round(25 000 000 / (4096 × 50) − 1)` = 121 | Calcul du code Freenove. |
| Registres | `MODE1 0x00`, `PRESCALE 0xFE`, `LED0_ON_L 0x06` (+4 par canal), `ALL_LED_OFF_H 0xFD` | `ALL_LED_OFF_H` bit 4 = coupure totale de toutes les sorties ; utilisé par l'arrêt d'urgence (ADR 0007). |

Conséquence : une PWM moteur à 50 Hz est basse (couple saccadé et bruit à faible vitesse). C'est
une contrainte matérielle acceptée, pas un choix logiciel.

### 4.2 Moteurs

Chaque moteur utilise deux canaux. Rapport cyclique `duty` dans `-4095..=4095` :

- **avant** (`duty > 0`) : canal « avant » à `duty`, canal « arrière » à 0 ;
- **arrière** (`duty < 0`) : canal « avant » à 0, canal « arrière » à `|duty|` ;
- **frein** (`duty == 0` chez Freenove) : les deux canaux à 4095 (court-circuit actif du moteur) ;
- **roue libre** (non utilisé par Freenove, utilisé par l'arrêt d'urgence) : les deux canaux à 0.

Sémantique retenue par TerraRover (choix logiciel, aligné sur Freenove) : une roue commandée à
`Speed::ZERO` est **freinée** (les deux canaux à 4095), jamais laissée en roue libre. La roue
libre n'est obtenue que par `Drivetrain::coast` ou par la coupure d'urgence (`ALL_LED_OFF`).

| Roue | Nom Freenove | Canal « avant » | Canal « arrière » | Position dans `set_motor_model` |
|---|---|---|---|---|
| Avant-gauche | `left_upper_wheel` | ch1 | ch0 | 1 |
| Arrière-gauche | `left_lower_wheel` | ch2 | ch3 | 2 |
| Avant-droit | `right_upper_wheel` | ch7 | ch6 | 3 |
| Arrière-droit | `right_lower_wheel` | ch5 | ch4 | 4 |

À confirmer roue par roue (roues levées) : le sens « avant » dépend du câblage des moteurs.
Le pilote des ponts en H (référence de la puce) et la tension moteur sont **à identifier** sur le PCB.

### 4.3 Servos

| Servo logique | Canal PCA9685 | Rôle | Sens |
|---|---|---|---|
| 0 | ch8 | Pan (horizontal) | **inversé** |
| 1 | ch9 | Tilt (vertical) | normal |
| 2–7 | ch10–ch15 | Non utilisés par le kit | normal |

- Impulsion : 500–2500 µs, neutre électrique 1500 µs (impulsion appliquée à l'initialisation).
- Conversion impulsion → registre : `ticks = pulse_µs × 4096 / 20 000` (résolution ≈ 4,9 µs).
- Formule d'angle Freenove (angle `0..=180`, `err` = correction de calibrage, défaut 10) :
  - servo 0 : `pulse = 2500 − (angle + err) / 0.09`
  - autres : `pulse = 500 + (angle + err) / 0.09`
  - le quotient est tronqué (`int()` Python) avant l'addition ou la soustraction ;
  - soit ≈ 11,1 µs par degré, résolution ≈ 0,44°.
- **Centre de montage** : le programme d'installation Freenove place les servos à `angle = 90`
  avec `err = 10` pendant le montage des palonniers, soit `int(100 / 0.09) = 1111`. Le centre
  mécanique correspond donc à **1389 µs pour le servo 0** (`2500 − 1111`) et **1611 µs pour le
  servo 1** (`500 + 1111`), et non à 1500 µs. L'adaptateur
  `PcaServo` doit reproduire cette référence (paramètres `center_pulse` et `inverted` dans la
  configuration), à **confirmer** sur le rover monté.
- **Montage du télémètre** : le mode « évitement d'obstacles » de Freenove balaie le servo 0 à
  30°, 90° et 150° et mesure la distance à chaque position. Le HC-SR04 est donc solidaire de la
  tête pan (**à confirmer**, ainsi que la position de la caméra sur cette tête). Conséquence
  logicielle : la tête est une ressource partagée entre la caméra et l'évitement d'obstacles
  (voir `architecture.md`, § 6).

## 5. ADS7830 : mesures analogiques

| Voie | Mesure | Conversion |
|---|---|---|
| 0 | Photorésistance gauche | `V = raw / 255 × Vref` |
| 1 | Photorésistance droite | `V = raw / 255 × Vref` |
| 2 | Tension batterie | `Vbat = raw / 255 × Vref × k` |

| Version du PCB | `Vref` | Facteur du pont diviseur `k` | Pleine échelle batterie |
|---|---|---|---|
| v1 | 3,3 V | 3 | 9,9 V |
| v2 | 5,2 V | 2 | 10,4 V |

- Octet de commande : `0x84 | ((((ch << 2) | (ch >> 1)) & 7) << 4)`, soit `0x84` (voie 0),
  `0xC4` (voie 1), `0x94` (voie 2). `0x84` = mode asymétrique (SD = 1) et bits PD = `01`
  (référence interne coupée, convertisseur actif), d'où la référence externe qui dépend du PCB
  (**à confirmer** sur la fiche technique de l'ADS7830).
- Le code Freenove relit l'octet jusqu'à obtenir deux lectures identiques, **sans limite** :
  l'adaptateur Rust bornera le nombre de tentatives et renverra une erreur au-delà.
- La version du PCB n'est **pas détectable** par logiciel : Freenove la demande à l'utilisateur
  (`params.json`). Chez nous, elle est un paramètre obligatoire de la configuration
  (`board.pcb_version`). Elle est marquée sur la sérigraphie du PCB (**à vérifier**).
- Seuils batterie (alerte, critique) : **à définir** une fois le type de pack confirmé.

## 6. GPIO (numérotation BCM = offset de ligne sur `gpiochip0`)

| GPIO | Sens | Fonction | Remarques |
|---|---|---|---|
| 2 / 3 | — | I²C1 SDA / SCL | Réservés au bus I²C |
| 10 | sortie | SPI0 MOSI → WS2812 | Réservé au SPI (connect v2). `dtparam=spi=on` réserve aussi GPIO 7, 8, 9 et 11 (CE1, CE0, MISO, SCLK) : ne pas les affecter à autre chose. |
| 14 | entrée | IR gauche | **⚠ aussi UART0 TX** |
| 15 | entrée | IR centre | **⚠ aussi UART0 RX** |
| 17 | sortie | Buzzer (actif à l'état haut) | |
| 22 | entrée | HC-SR04 echo | Niveau de l'echo (5 V ?) et éventuelle adaptation de niveau sur la carte **à confirmer** |
| 23 | entrée | IR droite | |
| 27 | sortie | HC-SR04 trigger | Impulsion ≥ 10 µs |

### ⚠ Conflit GPIO14/15 avec l'UART série

Sur Pi 3 et Zero 2 W, GPIO14/15 portent l'UART principal (console série). Si l'UART ou la console
série est actif :

- le Pi **pilote GPIO14 en sortie** (TX) alors que le capteur IR gauche pilote la même ligne :
  conflit électrique entre deux sorties ;
- les lectures IR gauche/centre sont fausses ;
- le noyau peut envoyer des messages de console sur la ligne.

Configuration requise (**à vérifier** sur l'image installée) : désactiver la console série
(`raspi-config` → Interface → Serial : pas de console de connexion), retirer `console=serial0,...`
de `cmdline.txt`, et ne pas activer `enable_uart=1`. L'adaptateur `IrLineSensor` vérifiera au
démarrage que les lignes 14 et 15 ne sont pas déjà réclamées par le noyau et échouera sinon.

### Suivi de ligne

- Codage Freenove : `valeur = (gauche << 2) | (centre << 1) | droite`, un bit à 1 signifiant
  « ligne détectée » sous ce capteur (déduit de la logique du mode : `2` = centre seul → tout droit,
  `7` = les trois → arrêt).
- Freenove lit les capteurs via `gpiozero.LineSensor`, qui lisse le signal (file de plusieurs
  échantillons). La **polarité électrique** (ligne = niveau haut ou bas) est **à confirmer** :
  elle est un paramètre de configuration (`active_low`) de l'adaptateur, le cœur ne voyant que
  « ligne détectée : oui/non ».

### Ultrasons

- Portée max. configurée : 3 m (aller-retour 6 m, soit ≈ 17,5 ms à 343 m/s).
- Freenove renvoie des centimètres ; le cœur utilise le newtype `Distance` (millimètres).
- D'après les fiches techniques usuelles du HC-SR04 (**à confirmer** sur le module livré) :
  intervalle recommandé ≥ 60 ms entre deux déclenchements (échos résiduels), et, sans obstacle,
  l'echo reste haut jusqu'à ≈ 38 ms, bien au-delà du timeout de 17,5 ms. L'adaptateur `HcSr04`
  doit donc purger les fronts en attente avant chaque déclenchement et refuser de redéclencher
  avant l'intervalle minimal (renvoyer alors la dernière mesure ou `Ok(None)`).

## 7. LED WS2812

| Carte de connexion | Pilotage | Ordre des couleurs |
|---|---|---|
| v2 | SPI0 CE0 (`/dev/spidev0.0`), mode 0, 8 bits SPI par bit WS2812 à 6,4 MHz | GRB |
| v1 | Bibliothèque `rpi_ws281x` (PWM/DMA, broche à identifier) | RGB |

TerraRover ne prend en charge que la **carte de connexion v2 (SPI)** dans un premier temps ;
la version de la carte de connexion est **à confirmer**. Prérequis : `dtparam=spi=on`.

## 8. Caméra

- Interface CSI, pilotée par libcamera (côté Python : `picamera2`).
- Flux vidéo par défaut 400 × 300 ; prévisualisation Freenove 640 × 480.
- Côté Rust : adaptateur par processus `rpicam-vid` (ADR 0005).
- Modèle de capteur, orientation (retournements `hflip`/`vflip`) et position sur la tête **à confirmer**.

## 9. Configuration du système (Raspberry Pi OS 64 bits) — à valider

```text
# /boot/firmware/config.txt
dtparam=i2c_arm=on
dtparam=spi=on
camera_auto_detect=1
# dtparam=i2c_arm_baudrate=400000   # optionnel, voir § 3
# enable_uart reste désactivé (conflit GPIO14/15, § 6)
```

## 10. Points restant à confirmer

1. Version du PCB (v1/v2) et de la carte de connexion (v1/v2).
2. `i2cdetect -y 1` : présence de `0x40`, `0x48`.
3. Sens « avant » de chaque moteur et correspondance des canaux.
4. Référence des ponts en H ; existence d'une broche `OE` du PCA9685 reliée à un GPIO (elle
   permettrait une coupure matérielle indépendante de l'I²C, voir ADR 0007).
5. Impulsions de centre des servos (1389/1611 µs) et sens positif du pan/tilt.
6. Montage du HC-SR04 et de la caméra sur la tête pan/tilt.
7. Polarité des capteurs IR ; désactivation effective de l'UART sur GPIO14/15.
8. Niveau logique de l'echo HC-SR04.
9. Type de batterie et seuils d'alerte/critique.
10. Pièces supplémentaires pour le Zero 2 W (nappe caméra, fixation).
