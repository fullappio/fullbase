# Notifications et usage

Preuve locale des routes `/v1/notifications` et `/v1/usage` : liste, lecture et
marquage lu des notifications du centre de console, logo Appwrite public avec
jeton de suivi, et agrégation des séries d’usage sur D1.

## Décisions

- **Modèle** : `platform_notifications` reprend le modèle de la référence
  (`messageId`, `type`, `channel`, `resourceType`, `resourceId`,
  `parentResourceType`, `parentResourceId`, `projectId`, `title`, `body`,
  `read`, `firstSeen`, `lastSeen`). `project_id` est le tenant propriétaire de
  la ligne (le projet `console`, comme `dbForPlatform` dans la référence) ;
  `target_project_id` est l’attribut `projectId` de la notification, le projet
  qu’elle concerne.
- **Permissions** : chaque ligne conserve les permissions de la référence dans
  la colonne `permissions`. La mise à jour exige `read` et `update` pour un
  rôle de l’appelant, donc la notification d’un autre utilisateur ou d’une
  équipe dont il n’a pas le rôle répond `401 user_unauthorized`, et une ligne
  absente répond `404 document_not_found`.
- **Liste** : uniquement `channel=console`, `resourceType=users` et
  `resourceId=<utilisateur>`, avec `queries[]` (mêmes attributs que
  `NotificationQueries`), `total`, `limit`/`offset` et curseur après/avant.
- **Logo** : l’SVG est embarqué dans le Worker, renvoyé en `image/svg+xml` avec
  `Cache-Control: no-store`, quel que soit le jeton. Les thèmes `system`,
  `light` et `dark` changent la couleur du wordmark. Un jeton valide
  (`purpose=notification_track`) marque la notification lue et avance
  `lastSeen`, sans réécrire `firstSeen`.
- **Producteurs** : la migration installe des déclencheurs bornés. Un journal
  de site écrit `sites.requests` et `network.requests`, une exécution écrit
  `executions`, et un message qui atteint `sent`/`failed` écrit
  `messages.sent`/`messages.failed`. Les mutations d’utilisateur et de fichier
  prêt mettent à jour un point `users`/`files.storage` par projet et par
  tranche de dix minutes, donc la série devient visible tout de suite.
  `workers/stats.rs` reste le producteur périodique des jauges ; les
  notifications de console n’ont pas de producteur local (le worker de
  notifications de la référence n’est pas porté) et se lisent par import.
- **Séries** : les événements viennent de `platform_usage_events` (producteurs
  ci-dessus ou pipeline), les jauges de `platform_usage_gauges` et, à défaut,
  d’un instantané réel des tables `platform_site_logs`,
  `platform_function_executions` et `platform_storage_files`. Une métrique sans
  source renvoie une série vide, jamais un chiffre inventé.
- **Paramètres** : `metrics`, `queries`, `interval`, `dimensions`, `startAt`,
  `endAt`, `orderBy`, `orderDir`, `limit`, `offset`, `aggregate`. `period` et
  `range` sont acceptés comme alias de `interval` et de la fenêtre implicite.

## Exécution

Construire le Worker, appliquer les migrations dans un état local vierge, puis
lancer la preuve Miniflare.

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-notifications-usage-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-notifications-usage-state

cd ../../..
node crates/fullboard/migration/fixtures/notifications-usage-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-notifications-usage-state/v3
```

La preuve crée le projet `notifications-usage`, ses clés synthétiques
`standard_synthetic_notifications_usage` (`usage.read`, `users.write`,
`buckets.write`, `files.write`) et
`standard_synthetic_notifications_usage_reader` (`project.read`), cinq
utilisateurs du projet `console`, une équipe et ses notifications.

| Scénario | Attendu |
|---|---|
| `list_own_console_notifications` | seules les notifications console de l’utilisateur sont listées, `read` reflète la ligne |
| `list_total_and_project_isolation` | `total=false` renvoie 0, une ligne d’un autre tenant/user est absente |
| `get_own_notification_only` | lecture de sa notification, `404 document_not_found` pour celle d’un autre |
| `mark_own_notification_read` | `PATCH read=true` renvoie le modèle à jour et la liste le reflète |
| `update_ownership_denied` | notification d’un autre utilisateur : `401 user_unauthorized` ; identifiant absent : `404` |
| `team_role_update` | le rôle `team:team-a/owner` peut marquer la notification d’équipe, un étranger non |
| `cursor_pagination` | `limit=1` puis `cursorAfter` avancent dans l’ordre `$sequence` |
| `pagination_total_cap` | 5001 lignes comptent `total=5000`, avec `total=false` à 0 |
| `pagination_tie_break` | à `$createdAt` égal, le secondaire est `$sequence` dans le sens de la tête, puis `$id` |
| `concurrent_update_is_atomic` | lectures et écritures concurrentes gardent la permission dans l’UPDATE ; l’étranger reste à 401 |
| `logo_headers_and_theme` | `image/svg+xml`, `Cache-Control: no-store`, thème sombre, thème invalide `400` |
| `logo_tracking_claims` | le jeton valide marque lu, `firstSeen` stable et `lastSeen` avancé ; jeton altéré ignoré |
| `usage_events_aggregation` | sommes par heure sur `platform_usage_events`, filtre `equal("resourceType", …)` |
| `usage_request_and_message_producers` | les déclencheurs écrivent `network.requests`, `sites.requests`, `executions` et `messages.sent` |
| `usage_empty_series` | métrique inconnue : `200` avec `points: []` pour events et gauges |
| `usage_gauges_last_and_max` | `last` garde le dernier échantillon du bucket, `max` le pic |
| `usage_range_and_period_aliases` | `range=4h` et `period=1h` donnent la même fenêtre que `startAt`/`interval` |
| `usage_mutation_producers` | création d’un utilisateur et envoi d’un fichier par l’API : `users` et `files.storage`/`storage` deviennent visibles ; fenêtre passée : série vide |
| `usage_scope_and_validation` | clé sans `usage.read` : `401 general_unauthorized_scope` ; attribut/méthode refusés : `400 general_query_invalid` |
| `usage_disabled` | `_APP_USAGE_STATS=disabled` : `403 general_usage_disabled` |

Sortie attendue :

```json
{"suite":"notifications-usage-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

## Limites

- Le JWT de suivi est vérifié en HS256 avec
  `_APP_NOTIFICATIONS_TRACKING_SECRET`; l’audit `notification.view` de la
  référence n’est pas publié.
- `aggregate=max` sur des gauges avec intervalle ne reconstitue pas le niveau
  hérité entre buckets ; chaque bucket expose son maximum local.
- `files.storage` et `users` sont produits par déclencheur dans une tranche de
  dix minutes : plusieurs mutations de la même tranche mettent à jour le même
  point, le balayage `workers/stats.rs` fournit le rythme de fond.
- Une fenêtre entièrement passée renvoie une série vide au lieu d’inventer un
  historique.
- Les métriques d’usage sans table locale (bande passante, pays, base de
  données, messages) restent vides tant que le pipeline ne les écrit pas.