---
date: 2026-12-04
type: amelioration
cible: apps/console/package.json (script generate:routes), apps/console/AGENTS.md
statut: ouvert
---

## Observation

`bun run generate:routes` (`tsr generate` seul) réécrit `src/routeTree.gen.ts`
sans le bloc `declare module '@tanstack/react-start' { interface Register … }`
que le plugin Vite de TanStack Start ajoute. Sans ce bloc, tous les types du
routeur retombent sur `AnyRouter` : le contrôle `Console / Checks` a échoué sur
`main` du 29 novembre au 4 décembre 2026 avec des dizaines d'erreurs de type
qui masquaient 17 vraies régressions.

## Contexte

Le fichier sans le bloc a été commité le 24–25 novembre (commits `bc963f075e` à
`e83a7d9852`), sans doute après un `generate:routes` lancé par un agent. `dev`
et `build` passent ensuite par Vite, qui remet le bloc, mais seulement dans
l'arbre de travail.

## Action proposée

Rendre `generate:routes` sûr : soit déclarer `Register` dans un fichier non
généré (en vérifiant que le plugin Vite ne crée pas de doublon), soit faire
échouer un contrôle quand `routeTree.gen.ts` ne se termine pas par le bloc
`Register`. Ajouter une ligne dans `apps/console/AGENTS.md` : ne jamais commiter
un `routeTree.gen.ts` produit par `tsr generate` seul.

## Critère de vérification

Après `bun run generate:routes`, `git diff src/routeTree.gen.ts` est vide, ou
un contrôle local échoue en nommant le bloc manquant.
