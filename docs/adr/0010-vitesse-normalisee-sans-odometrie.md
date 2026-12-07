# ADR 0010 — Vitesse exprimée en rapport de puissance normalisé, sans odométrie

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect

## Contexte

Les moteurs du kit n'ont pas d'encodeurs : le logiciel ne connaît ni la vitesse réelle des roues
ni la distance parcourue. La vitesse obtenue pour un rapport cyclique donné varie avec la tension
de la batterie, la charge, le sol et l'usure. Le code Freenove manipule des duty bruts
(−4095..4095). Il faut une unité de domaine honnête pour `Speed` et un modèle de cinématique.

## Décision

- `Speed` est un **rapport de puissance normalisé** dans `[-1, 1]` (newtype `f32`), pas une
  vitesse physique. La conversion vers le duty PCA9685 se fait uniquement dans `PcaDrivetrain`.
- Cinématique de **direction par patinage** (skid steer) : `kinematics::mix_arcade(throttle, turn)`
  produit les mêmes valeurs pour les deux roues d'un côté, avec normalisation si une valeur dépasse 1.
- Les modes de conduite raisonnent en rapports ; leurs seuils et vitesses sont configurables.
- **Vitesse nulle = frein** : une roue commandée à `Speed::ZERO` est freinée activement (les deux
  entrées du pont en H à 4095, comme Freenove). La roue libre n'est obtenue que par
  `Drivetrain::coast` ou par la coupure d'urgence. Un `Speed` non nul dont le duty arrondi vaut 0
  (`|ratio| < 1/8190`) freine aussi, comme une vitesse nulle. Construction saturante :
  `Speed::from_ratio_saturating` ; construction stricte : `TryFrom<f32>`.
- Une compensation optionnelle de tension batterie (rapport nominal / tension mesurée, comme le
  fait Freenove pour la rotation) pourra être ajoutée dans le `SpeedGovernor`.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| `Speed` en m/s | Fausse précision : aucun capteur ne permet de la garantir ; nécessiterait un étalonnage non disponible. |
| Duty brut (`i16`) dans le cœur | Détail matériel (12 bits du PCA9685) qui fuirait dans le domaine. |
| Odométrie estimée (intégration temps × puissance) | Erreur cumulative trop grande pour être utile ; trompeuse pour la navigation. |
| Vitesse nulle = roue libre | Le rover continue sur son élan et dévale une pente ; comportement différent du code de référence. |

## Conséquences

- ✅ Le cœur reste indépendant du contrôleur PWM ; la simulation interprète `Speed` avec un
  gain réglable.
- ✅ Arrêt franc et identique au comportement Freenove connu de l'utilisateur.
- ⚠️ Freinage actif permanent à l'arrêt (pont en H en court-circuit) : sans consommation notable
  selon le principe des ponts en H, à confirmer sur la référence du pilote (`materiel.md` § 10).
- ⚠️ La navigation par distance parcourue est impossible en l'état ; elle exigera des capteurs
  (encodeurs, IMU, vision) et un nouvel ADR, avec une unité physique distincte (ex. `Velocity`).
- ⚠️ Le comportement des modes dépend de la tension batterie tant que la compensation n'existe pas.
