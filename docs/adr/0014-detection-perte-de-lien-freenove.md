# ADR 0014 — Détection de la perte de lien du protocole Freenove

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect, sur constat de la revue rust-senior-developer
- **Amende** : ADR 0007 (couche 2) et ADR 0009 (`command_server`, Conséquences)
- **Complété par** : ADR 0015 (protocole TRP : heartbeat, homme mort et délai de lien de 1 s
  pour le client navigateur)

## Contexte

L'ADR 0007 (couche 2) et l'ADR 0009 prévoyaient `Command::LinkLost` « à la déconnexion ou au
timeout de lecture ». Le relevé du client Freenove (`protocole-freenove.md` § 5 et § 6,
**vérifié** dans `Client/Main.py`) invalide le timeout de lecture court :

- le client n'envoie qu'**un** `CMD_MOTOR` à l'appui d'une touche (répétition automatique
  ignorée) et `CMD_MOTOR#0#0#0#0` au relâchement ; il reste muet pendant l'appui ;
- en dehors des touches, il n'émet que `CMD_POWER`, toutes les **60 s** ;
- il n'a pas de heartbeat.

Un timeout de lecture inférieur à 60 s couperait donc des connexions saines. À l'inverse, sans
autre mécanisme, une connexion **à demi ouverte** (client disparu sans FIN ni RST : Wi-Fi
perdu, PC en veille, batterie du téléphone vide) n'est jamais signalée par `read` : le rover ne
s'arrêterait que par le timeout de commande (couche 1), et pas du tout dans un mode autonome.

Enfin, `Stop` et `LinkLost` sont des ordres envoyés **une seule fois** : les perdre parce que la
file de commandes est pleine laisserait rouler le rover.

## Décision

Pour l'adaptateur Freenove (`remote::freenove::command_server`), la perte de lien est détectée
par trois mécanismes cumulés ; chacun produit `Command::LinkLost` :

1. **Déconnexion ou erreur d'E/S** : fin de flux (FIN), RST, erreur de lecture ou d'écriture,
   écriture bloquée au-delà de `remote.write_timeout` (1 s). Détection immédiate (≤ une période
   de scrutation, 50 ms).
2. **Keepalive TCP** sur la connexion de commandes (`remote::freenove::keepalive`,
   `TcpKeepalive`, options de socket via `rustix::net`, Linux seulement) : `SO_KEEPALIVE` avec
   `remote.keepalive_idle` (2 s, `"0s"` désactive), `remote.keepalive_interval` (1 s) et
   `remote.keepalive_count` (3) ; secondes entières, arrondies au-dessus ; validés au chargement aux limites du noyau (32 767 s,
   127 sondes). Une connexion à demi ouverte sans données sortantes en attente est déclarée
   morte en 2 s + 3 × 1 s = **5 s** après le dernier segment reçu ; la lecture suivante échoue
   (cas 1). Le keepalive n'émet aucune donnée applicative : le client Freenove n'en voit rien.
   **`TCP_USER_TIMEOUT`** est réglé sur ce même délai total (5 s) : quand des données
   sortantes (télémétrie) attendent un acquittement, le keepalive ne sonde pas et ce sont les
   retransmissions qui jouent ; sans cette option, le noyau les poursuivrait une quinzaine de
   minutes. Un échec d'une option est journalisé et le service continue (le keepalive ne fait
   qu'accélérer la détection).
3. **Silence applicatif** : aucune ligne reçue depuis `remote.idle_timeout` (**75 s** par
   défaut, `"0s"` = désactivé). Valeur supérieure à la période de `CMD_POWER` (60 s) avec une
   marge ; c'est le filet quand le keepalive est désactivé ou indisponible (hors Linux).

Livraison au cœur :

- `LinkLost` **et** `Stop` sont **réessayés** tant que la file de commandes est pleine
  (abandon seulement si la boucle de contrôle a disparu ou à l'arrêt) ; les réessais ne
  bloquent que le thread `remote-cmd`. Les autres commandes sont abandonnées si la file est
  pleine.

Ce qui ne change pas :

- la couche 2 de l'ADR 0007 reste « `LinkLost` → `brake()`, `Idle`, y compris en mode
  autonome » ; seule sa détection est précisée ici ;
- la couche 1 (`rover.safety.command_timeout`) reste en place.

Valeur par défaut de `rover.safety.command_timeout` — **décision de l'utilisateur
(2026-12-07) : 5 s** pour le rover réel (auparavant 500 ms, laissée à trancher). Avec 500 ms,
une touche maintenue du client Freenove arrêtait le rover au bout de 0,5 s : sûr, mais
inutilisable. Avec 5 s, une touche maintenue roule au plus 5 s ; en contrepartie, la course
sans opérateur joignable en mode manuel peut durer jusqu'à 5 s quand la perte de lien n'est
pas détectée plus tôt (tableau de risque résiduel ci-dessous). `config/sim.toml` garde 5 s ;
un client qui répète ses ordres (protocole maison, 10 Hz) peut revenir à un délai court par
configuration.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Timeout de lecture court (2 s, `link_timeout`) | Coupe toute connexion saine : le client se tait pendant l'appui et entre deux `CMD_POWER` (60 s). |
| `idle_timeout` seul | Une connexion à demi ouverte n'est détectée qu'au bout de 75 s. |
| Keepalive TCP sans `TCP_USER_TIMEOUT` | Inopérant tant que des données sortantes ne sont pas acquittées (télémétrie demandée) : détection renvoyée à `idle_timeout` (75 s). |
| `TCP_USER_TIMEOUT` seul | Ne détecte pas une connexion à demi ouverte sans données sortantes : il faut le keepalive pour provoquer des envois. |
| Heartbeat applicatif (`require_heartbeat`) | Le client Freenove n'en envoie pas ; prévu pour le protocole maison (ADR 0009). |
| Abandonner `Stop` comme les autres commandes si la file est pleine | Un relâchement perdu laisserait rouler le rover jusqu'au timeout de commande. |

## Conséquences

- ✅ Le client Freenove fonctionne sans heartbeat ni coupure intempestive.
- ✅ Déconnexion franche : arrêt en ≈ 100 ms (scrutation + cycle de contrôle).
- ✅ Connexion à demi ouverte, avec ou sans télémétrie en attente d'acquittement : arrêt en
  ≈ **5,1 s** (keepalive ou `TCP_USER_TIMEOUT`, sur Linux).
- ⚠️ **Risque résiduel chiffré** (durée pendant laquelle le rover peut continuer sans
  opérateur joignable) :

  | Situation | Borne |
  |---|---|
  | `Active(Manual)`, déconnexion franche (FIN, RST, erreur d'E/S) | ≈ 0,1 s (couche 2) |
  | `Active(Manual)`, `command_timeout` = 5 s (**défaut**), lien à demi ouvert, Linux | min(5 s, ≈ 5,1 s) = **5 s** (couche 1, à 0,1 s près de la couche 2) |
  | `Active(Manual)`, `command_timeout` = 5 s (**défaut**), keepalive désactivé ou hors Linux | **5 s** (couche 1) |
  | `Active(Manual)`, `command_timeout` réduit à 500 ms (configuration) | 0,5 s (couche 1), quelle que soit la détection |
  | Mode autonome, lien à demi ouvert, aucune donnée sortante en attente | ≈ 5,1 s (keepalive) |
  | Mode autonome, lien à demi ouvert, télémétrie en attente d'acquittement | ≈ 5,1 s (`TCP_USER_TIMEOUT`) |
  | Mode autonome, keepalive désactivé (`keepalive_idle = "0s"`) ou hors Linux (simulation sur PC) | jusqu'à **75 s** (`idle_timeout`) |
  | Mode autonome, keepalive désactivé **et** `idle_timeout = "0s"` | non borné par le lien : seuls l'obstacle, la batterie et un arrêt local arrêtent le rover |

  Avec le défaut de 5 s, le mode manuel est donc toujours borné à 5 s, même sans keepalive :
  la couche 1 ne dépend pas du lien.

  En mode autonome, le rover continue d'appliquer sa stratégie (évitement d'obstacles,
  suivi de ligne) : le risque est la perte de contrôle par l'opérateur, pas une course
  aveugle.
- ⚠️ Les valeurs 2 s / 1 s / 3 sondes et 75 s sont à valider sur le réseau Wi-Fi réel (une
  coupure Wi-Fi de plus de 5 s ferme la connexion ; le client doit alors se reconnecter).
- ⚠️ `TCP_USER_TIMEOUT` coupe aussi une connexion saine dont les acquittements tardent plus
  de 5 s (Wi-Fi très dégradé) : comportement voulu, le client doit se reconnecter.
- ⚠️ Hors Linux, `TcpKeepalive` n'applique rien (`KeepaliveSupport::Unsupported`) : seuls
  les cas 1 et 3 s'appliquent.
- ⚠️ `command_timeout` à 5 s par défaut (décision de l'utilisateur) : en mode manuel, une
  touche maintenue après une perte de lien non détectée peut faire rouler le rover jusqu'à 5 s
  (distance parcourue à mesurer sur le rover réel : pas d'odométrie, ADR 0010).
