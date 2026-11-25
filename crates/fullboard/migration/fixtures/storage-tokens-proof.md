# Jetons de fichiers du stockage

Preuve locale des routes `tokens` de la référence
(`src/Appwrite/Platform/Modules/Tokens/Http/Tokens/**`) : création, lecture,
liste, mise à jour d’expiration, révocation, usage sur `download`, `view` et
`preview`, refus du mauvais fichier, du mauvais bucket, du mauvais projet et
rejeu après révocation.

## Décisions

- **Secret JWT, pas de secret stocké** : la référence persiste un secret
  aléatoire de 128 caractères avec le filtre `encrypt`, mais ne le relit jamais
  pour valider une requête : seul le `tokenId` du JWT est utilisé pour charger
  le document, puis les séquences internes du document décident de l’accès.
  Le portage ne stocke donc aucun secret : `platform_file_tokens.response`
  contient le modèle public sans `secret`, et le JWT est re-signé à chaque
  lecture à partir des métadonnées, comme le filtre `ResourceToken::filter` de
  la référence. Il n’y a ni empreinte à calculer ni secret à masquer après
  création : le JWT n’existe qu’en réponse et dans la colonne `response` il est
  absent (vérifié par la preuve). Les déclencheurs d’événements recopient ce
  modèle sans JWT, conformément au RFC. Le modèle omet aussi
  `resourceInternalId` et `$updatedAt`, et `accessedAt` vaut `""` tant
  qu’aucun accès n’a eu lieu, comme le défaut du modèle `ResourceToken`.
- **Ordre de liste** : `$sequence` utilise `source_sequence` (la séquence
  d’origine d’un jeton importé) et retombe sur `rowid` pour un jeton natif,
  casté en entier pour garder l’ordre numérique de la référence.
- **Signature et rotation** : le JWT est signé avec
  `_APP_OPENSSL_KEY_V{_APP_OPENSSL_KEY_CURRENT}` et vérifié contre toutes les
  versions depuis `_APP_OPENSSL_KEY_OLDEST` (`Keys::accepted`). La preuve
  configure `CURRENT=2`, `OLDEST=1` : un jeton créé est signé par V2, et un
  jeton historique signé par V1 reste accepté. La vérification HMAC utilise
  `Mac::verify_slice`, à temps constant, et refuse un en-tête `alg` différent
  de HS256 ou un `kid`.
- **Liaison projet** : un jeton émis par le portage porte la revendication
  `project` en plus des revendications de la référence (`tokenId`,
  `resourceId`, `resourceType`, `resourceInternalId`, `iat`, `exp`). La
  vérification D1 exige que le projet de la ligne, du bucket, du fichier et de
  la revendication coïncident. Les lignes importées de la référence sont
  marquées `legacy = 1` : elles acceptent un JWT sans `project`, avec les
  séquences internes `bucket:file` d’origine. Un jeton émis par l’ancien
  serveur après le dernier import (ligne `legacy = 0`, JWT sans `project`)
  est refusé ; le basculement doit donc suivre le dernier import.
- **Expiration** : `expire` est validé comme date ISO 8601 future à la création
  et à la mise à jour (`general_argument_invalid`, « Value must be valid date in
  the future ») ; `null` ou l’absence de corps efface l’expiration, comme le
  paramètre `Nullable` de la référence. La colonne `expires_at_ms` est la
  source de vérité pour l’accès ; le JWT porte `exp` en secondes. Un jeton
  expiré reste lisible par `GET /v1/tokens/:tokenId` (la référence ne filtre
  pas l’expiration sur ces routes) mais n’ouvre plus de fichier. Le balayage
  Cron de `workers::deletes::file_tokens` supprime les lignes expirées ; aucun
  balayage équivalent n’apparaît dans la référence, et l’effet observable sur
  l’accès est nul.
- **Révocation et rejeu** : il n’y a ni usage unique ni rotation dans la
  référence. La révocation est la suppression de la ligne ; un JWT encore
  valide qui la référence est refusé après suppression, et les routes `GET`,
  `PATCH` et `DELETE` renvoient `404 token_not_found`.
- **Portée et rôles** : `tokens.read` pour `GET`, `tokens.write` pour `POST`,
  `PATCH`, `DELETE`. Comme dans la référence, une clé standard du projet
  contourne les ACL de bucket et de fichier (`Authorization::setStatus(false)`
  côté PHP, `actor.key` côté Worker) ; un invité n’obtient l’accès que par le
  jeton. Les scopes manquants renvoient `401 general_unauthorized_scope`, une
  clé inconnue `401 user_unauthorized`. Le mode administrateur (session
  Console) et les limites d’abus de la référence restent non raccordés, comme
  indiqué dans le RFC ; les routes sont donc utilisables par clé uniquement.
- **Réponses** : `POST` → `201` avec le modèle `{ $id, $createdAt, resourceId,
  resourceType, expire, secret, accessedAt }`, `accessedAt` valant `""` tant
  que le jeton n’a pas été lu ; `GET`/`PATCH` → `200` ;
  `GET` liste → `200 { total, tokens }` ; `DELETE` → `204`. Le bucket manquant
  renvoie `404 storage_bucket_not_found`, le fichier `404
  storage_file_not_found`, le jeton `404 token_not_found`, un identifiant
  invalide `400 general_argument_invalid`. Aucune réponse ne contient
  `resourceInternalId` ni `$updatedAt`, comme le modèle de la référence.
- **Suivi d’accès** : la première lecture met à jour `accessedAt` et
  `accessed_at_ms` ; une seconde lecture dans les 24 heures ne réécrit pas la
  ligne, comme `APP_RESOURCE_TOKEN_ACCESS`.

## Routes

| Référence | Worker | Statut |
|---|---|---|
| `GET /v1/tokens/buckets/:bucketId/files/:fileId` (`tokens.read`) | `storage::tokens::Route::List` | portée |
| `POST /v1/tokens/buckets/:bucketId/files/:fileId` (`tokens.write`) | `Route::Create` | portée |
| `GET /v1/tokens/:tokenId` (`tokens.read`) | `Route::Get` | portée |
| `PATCH /v1/tokens/:tokenId` (`tokens.write`) | `Route::Update` | portée |
| `DELETE /v1/tokens/:tokenId` (`tokens.write`) | `Route::Delete` | portée |

## Matrice des écarts

| Sujet | Référence | Portage | Décision |
|---|---|---|---|
| Stockage du secret | `secret` aléatoire, filtre `encrypt`, jamais vérifié | aucun secret stocké ; JWT re-signé depuis les métadonnées | divergence sûre, supprime un credential mort au repos |
| Vérification | HMAC HS256, plage de clés | identique, `verify_slice` à temps constant | conforme |
| Expiration | `DatetimeValidator(requireDateInFuture)` ; accès refusé si `expire` passé | identique ; `expires_at_ms` + `exp` JWT | conforme |
| Balayage des jetons expirés | absent | Cron `deletes.file_tokens` | ajout sans effet observable |
| Usage unique / rotation | absent | absent | non applicable |
| Révocation | suppression de ligne | identique | conforme |
| Portée des routes | `tokens.read` / `tokens.write` | identique | conforme |
| ACL bucket/fichier | contournée pour une clé standard | contournée pour une clé (`actor.key`) | conforme |
| Mode administrateur | `AuthType::ADMIN` accepté | refusé (session) | écart connu du RFC |
| Limites d’abus | `Limit::attempts` sur create/update/delete | absent | écart connu du RFC |
| Isolation projet | collection du projet | `project_id` sur chaque requête + revendication `project` | conforme, plus strict |
| Jeton émis par l’ancien serveur après import | n/a | refusé si `legacy = 0` | limite de bascule documentée |
| Modèle de réponse | sans `resourceInternalId` | identique depuis ce correctif | conforme |
| Mise à jour | réécrit `expire` et `$updatedAt` | identique depuis ce correctif | conforme |
| Mauvais fichier | `401 user_unauthorized` | `401 user_unauthorized` | conforme |
| Mauvais bucket | selon ACL normale | `401 user_unauthorized` | plus strict (pas de repli ACL avec un jeton étranger) |
| Filtres de liste | `expire` + internes | `expire` + internes ; attribut inconnu → `501 general_query_unsupported` | écart du moteur de requêtes partagé, hors `tokens.rs` |
| Audit | `token.create`, `tokens.update`, `tokens.delete` | déclencheurs D1, ressource `tokens/{id}` pour update/delete | `delete` devrait être `token/{id}` ; correction dans `0015_file_tokens.sql`, hors périmètre |

## Exécution

Construire le Worker, appliquer les migrations dans un état local vierge, puis
lancer la preuve Miniflare.

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-tokens-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-tokens-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-tokens-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-tokens-state/v3
```

## Scénarios

| Scénario | Attendu |
|---|---|
| `create_read_list_update_access` | création `201` sans `secret` stocké, JWT signé V2, lecture et liste stables, expiration posée puis effacée, filtre `expire`, téléchargement, `Range`, aperçu et `accessedAt` limité à une écriture par jour |
| `wrong_file_bucket_project_denied` | jeton d’un autre fichier, d’un autre bucket, d’un autre projet ou jeton illisible : `401` ; `GET`/création inter-projets : `404` |
| `scope_and_project_isolation` | clé `tokens.read` en écriture, clé `tokens.write` en lecture et clé sans scope : `401 general_unauthorized_scope` ; isolation des projets |
| `expiry_enforced` | jeton court utilisé avant l’échéance puis refusé après ; expiration forcée en D1 refusée malgré un JWT valide ; `GET` reste `200` |
| `revocation_refuses_replay` | `DELETE 204`, ligne supprimée, rejeu du JWT `401`, `GET`/`PATCH`/`DELETE` `404 token_not_found` |
| `legacy_and_signature_verification` | JWT historique sans `project` signé V1 accepté ; signature altérée, revendication incohérente et JWT expiré refusés |
| `validation_and_error_shapes` | dates passées, types invalides, corps non-objet, bucket/fichier/jeton absents, identifiants invalides, en-têtes de réponse |
| `secret_never_persisted` | aucune colonne `response` ni charge d’événement ne contient `secret` ou `resourceInternalId` |

Sortie attendue :

```json
{"suite":"storage-tokens-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

## Intégration de livraison

`file_grant` est déjà branché dans `crates/fullboard/worker/src/storage/files.rs`
(ligne 84) pour `download`, `view` et `preview` ; aucun fichier détenu par
l’agent chiffrement n’a été modifié. La preuve exerce cette ligne de bout en
bout à travers le stockage R2.