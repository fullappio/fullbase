---
date: 2026-12-04
type: amelioration
cible: apps/console/tests/unit (tests happy-dom et mock.module)
statut: ouvert
---

## Observation

Les tests unitaires de la Console dépendent de l'ordre des fichiers. Avec
`bun test --randomize --seed=<n> tests/unit`, plusieurs tests échouent selon la
graine : `AddSmtpDomainWizard claim step` (corrigé le 4 décembre 2026),
`isInitRecapPromoPath` (graines 4 et 7), `GitHub Education entry points` et
`resolveMagicUrlRedirect` (graine 20), et `native OAuth2 relay auth redirects`
(corrigé le 4 décembre 2026 : un fichier précédent laissait `window` sans
`localStorage`). L'ordre du runner GitHub diffère de
l'ordre local : le premier a fait échouer le CI alors que tout passait en local.

## Contexte

Bun charge tous les fichiers dans un seul processus. React et son scheduler
restent en cache avec la fenêtre happy-dom du premier fichier qui les importe ;
après `GlobalRegistrator.unregister()`, une mise à jour hors `act` n'est plus
jamais traitée. Des `mock.module` et des globales (`window`, `localStorage`)
mal restaurés fuient aussi d'un fichier à l'autre.

## Action proposée

Lancer `test:unit` avec plusieurs graines `--randomize` en local (ou en CI) et
corriger chaque test qui échoue à la source : `await act(async …)` autour des
actions asynchrones, restauration des descripteurs de globales, restauration
des modules mockés.

## Critère de vérification

`for s in 1 … 20; do bun --no-env-file test --randomize --seed=$s tests/unit; done`
ne signale aucun échec.
