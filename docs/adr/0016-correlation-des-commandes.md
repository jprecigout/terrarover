# ADR 0016 — Corrélation des commandes et de leur résultat dans le cœur

- **Statut** : accepté (décision de l'utilisateur, 2026-12-07)
- **Date** : 2026-12-07
- **Décideurs** : software-architect, utilisateur
- **Amende** : ADR 0009 (« sans modification du cœur ») pour ce seul point
- **Utilisé par** : ADR 0015 (acquittement `Outcome` du protocole TRP)

## Contexte

Le protocole TRP (ADR 0015) veut dire au client si un ordre a été **accepté par la machine
d'états**, pas seulement déposé dans la file. Aujourd'hui :

- le canal de commandes transporte des `Command` nues (`SyncSender<Command>`) ;
- `Rover::handle_command` rend `Result<(), CommandRejected>` au seul thread `control`, et
  publie `RoverEvent::CommandRejected { command, reason }` sans identifiant ;
- une commande acceptée ne produit aucun événement.

L'adaptateur ne peut donc pas relier un résultat à l'ordre qu'il a envoyé : deux `Stop`
successifs sont indiscernables.

## Décision

Ajouts dans `terrarover_core::command` et `terrarover_core::event`, compatibles avec le code
existant :

```rust
/// Correlation identifier allocated by the shared `RequestIds` allocator (Newtype).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(core::num::NonZeroU64); // private: only `RequestIds::next()` creates one, `get()` reads it

/// A command plus an optional correlation identifier.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// `None`: nobody waits for the outcome (Freenove, supervisor, drive stream).
    pub id: Option<RequestId>,
    /// The command itself.
    pub command: Command,
}

impl From<Command> for Request { /* id: None */ }

// RoverEvent (non_exhaustive): new variant
/// Outcome of a request that carried an identifier.
CommandOutcome { id: RequestId, result: Result<(), CommandRejected> },
```

- `Rover::handle_request(&mut self, Request) -> Result<(), CommandRejected>` : traite la
  commande comme aujourd'hui, puis publie `CommandOutcome` **si** `id` est présent.
- `Rover::handle_command(c)` reste et appelle `handle_request(c.into())` : comportement,
  tests et `RoverEvent::CommandRejected` inchangés.
- Le canal de commandes devient `SyncSender<Request>` / `Receiver<Request>` ; les producteurs
  existants (serveur Freenove, superviseur, signaux) envoient `command.into()`.
- Les identifiants viennent d'un **allocateur unique** (`RequestIds`, compteur atomique
  partagé par `Arc`, injecté à la composition) : deux adaptateurs ne peuvent pas tirer le
  même identifiant, et chacun ignore sans ambiguïté les `CommandOutcome` qu'il n'a pas émis.
  64 bits : jamais réutilisés au cours d'une exécution.
- En cas de refus d'une requête identifiée, le rover publie **les deux** événements :
  `CommandRejected` (inchangé, pour les journaux) puis `CommandOutcome`.
- Pour `SetLeds` et `SetBuzzer`, `Ok` signifie « relayé à l'`IndicatorObserver` » (ADR 0012),
  pas « appliqué au matériel ».

```mermaid
sequenceDiagram
    participant T as trp::control
    participant CH as canal Request
    participant RV as Rover
    participant O as ChannelObserver (TRP)

    T->>CH: try_send(Request { id: 42, SetMode })
    CH->>RV: handle_request
    RV->>RV: dispatch (machine d'états)
    RV->>O: RoverEvent::CommandOutcome { id: 42, Err(HeadBusy) }
    O->>T: événement relayé
    T->>T: id 42 → seq 7 de la session
```

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Identifiant dans chaque variante de `Command` | Pollue toutes les variantes et tous les tests ; la commande n'est plus une simple donnée comparable |
| Canal de réponse (`SyncSender`) dans la requête | Couple le cœur à un mécanisme de transport ; un canal par requête à 10 Hz |
| Identifiant ajouté à `RoverEvent::CommandRejected` seulement | Pas de confirmation positive : l'absence de refus ne prouve pas le traitement (requête encore en file) |
| Rapprocher les refus par égalité de commande (FIFO) | Faux dès que deux commandes identiques se suivent ou qu'une est acceptée |

## Notes de mise en œuvre (2026-12-07, étape 1 du plan de l'ADR 0015)

Écarts entre la décision ci-dessus et le code, validés en revue :

| # | Décision | Code | Raison |
|---|---|---|---|
| 1 | `handle_command` appelle `handle_request` | **`handle_request` appelle `handle_command`**, puis publie `CommandOutcome` si `id` est présent | Comportement identique (`CommandRejected` puis `CommandOutcome`, rien de plus pour une requête anonyme) ; `handle_command` reste inchangé |
| 2 | `From<Command>` seul | Ajouts : `Request::correlated(id, command)`, `RequestIds::new()` (`const`), `RequestId::get()`, `PartialOrd`/`Ord` sur `RequestId` | Construction lisible d'une requête corrélée ; allocateur constructible en `static` ; tri dans les tests et les journaux |
| 3 | `Arc<RequestIds>` injecté à la composition | **Pas encore injecté** : aucun adaptateur n'émet d'identifiant | Sera injecté avec son premier consommateur, `remote::trp` (étape 5 du plan de l'ADR 0015) |
| 4 | Diffusion vers plusieurs adaptateurs | `ChannelObserver::with_filter(sender, EventFilter)` ; `ChannelObserver::new` garde le filtre Freenove (`freenove_events`) | Un observateur par adaptateur (ADR 0015 § 9) ; le filtre TRP viendra avec TRP |
| 5 | (2026-12-10) Conséquences : « le client TRP considère un `Outcome` absent au bout de 1 s comme inconnu » | La page n'a **pas** de délai : elle garde ses 64 derniers ordres en attente (`terrarover-pilot-web`, `ControlPilot`), un `Outcome` qui ne vient pas laisse l'ordre sans résultat affiché ; l'état est relu dans `Pong` et la télémétrie | Un délai fixe aurait déclaré « inconnu » un résultat simplement lent ; règle du client : `protocole-trp.md` § 7 |

## Conséquences

- ✅ Acquittement « accepté / refusé par la machine d'états », sans ambiguïté.
- ✅ Producteurs existants inchangés hors du type du canal (`command.into()`).
- ✅ Les commandes restent de simples données (pattern Command, `design-patterns.md` § 5).
- ⚠️ Changer le canal ne suffit pas pour qu'un adaptateur reçoive `CommandOutcome` : il lui
  faut son propre `ChannelObserver`, avec un filtre qui garde cet événement (ADR 0015 § 9 ;
  `ChannelObserver::with_filter`, note de mise en œuvre n° 4).
- ⚠️ Un `CommandOutcome` peut être perdu si le canal d'événements de l'adaptateur est plein :
  le client TRP considère un `Outcome` absent au bout de 1 s comme « inconnu » et relit l'état
  dans la télémétrie (remplacé : note de mise en œuvre n° 5, pas de délai dans la page).
- ⚠️ À mettre à jour dans le même commit que le code : `architecture.md` § 5.7, § 10 (type du
  canal) et § 3.3 n° 11 (`ChannelObserver`), table des threads de
  `crates/terrarover/src/runtime.rs`, `design-patterns.md` (Newtype `RequestId`).
