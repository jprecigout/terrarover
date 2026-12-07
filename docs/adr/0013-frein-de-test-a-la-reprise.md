# ADR 0013 — Frein de test écrit par `handle_command` lors d'une reprise après panne

- **Statut** : accepté (décision de l'utilisateur)
- **Date** : 2026-12-07
- **Décideurs** : utilisateur, sur proposition de rust-senior-developer et software-architect
- **Amende** : ADR 0011 (point 4)

## Contexte

L'ADR 0011 (point 4) garantit l'ordre « drapeau abaissé, puis écriture » en posant que
`Rover::handle_command` n'écrit **jamais** sur les actionneurs. Or `architecture.md` § 8 exige
qu'un `Resume` depuis `Halted(Fault)` ne soit accepté que si un `brake()` de test réussit :
la réponse de `handle_command` (acceptée ou refusée) dépend donc d'une écriture. Les deux
règles se contredisent ; l'implémentation devait trancher.

## Décision

- La seule écriture autorisée dans `handle_command` est le **frein de test** d'un `Resume` reçu
  en `Halted(Fault)`. C'est un freinage, donc une écriture dans le sens sûr.
- Si ce frein échoue, le `Resume` est **refusé immédiatement** (`CommandRejected::HaltCauseActive`,
  événement `CommandRejected`) et le rover reste en `Halted(Fault)`.
- Ce frein n'est jamais tenté si la batterie interdit la reprise (tension filtrée sous le seuil
  critique plus l'hystérésis), vérification faite en premier quelle que soit la raison d'arrêt.
- Aucune autre commande n'écrit sur les actionneurs. En particulier, `Resume` depuis
  `Halted(LoopStalled)` n'écrit rien : l'ordre « drapeau abaissé (par le runtime), puis écriture
  (au `tick` suivant) » de l'ADR 0011 reste entièrement garanti.

## Alternatives considérées

| Alternative | Pourquoi écartée |
|---|---|
| Frein de test au premier `tick` après le `Resume` (accepter puis revenir en `Halted(Fault)` si le frein échoue) | `handle_command` répondrait « accepté » pour une reprise qui échoue aussitôt : réponse trompeuse pour l'opérateur, transition `Idle` fantôme suivie d'un retour en `Fault`. |
| Accepter tout `Resume` depuis `Fault` sans test | Contraire à `architecture.md` § 8 ; une panne permanente ferait alterner `Idle` et `Fault` à chaque tentative. |

## Conséquences

- ✅ La réponse à `Resume` reflète l'état réel de la chaîne de traction.
- ✅ L'ADR 0011 reste valable pour `Halted(LoopStalled)`, seul cas où l'ordre drapeau/écriture compte.
- ⚠️ `handle_command` peut, dans ce seul cas, effectuer une transaction I²C (quelques millisecondes)
  dans le thread de contrôle ; le coût est négligeable devant la période de 50 ms.
- ⚠️ Si le `TripFlag` est levé alors que le rover est en `Halted(Fault)`, le frein de test est
  refusé : c'est la raison pour laquelle `WatchdogTripped` prime sur `Fault` (ADR 0011,
  `architecture.md` § 8).
