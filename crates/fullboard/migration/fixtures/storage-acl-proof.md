# ACL des buckets et fichiers du stockage

Preuve locale de la matrice de permissions Storage : buckets `any`, `users`,
`user` et `team`, fichiers protégés par `fileSecurity`, listes filtrées par
rôle, mutations et refus d’identifiants erronés ou inter-projets.

## Décisions

- **Acteurs synthétiques** : la preuve crée le projet `storage-acl`, sa clé
  `standard_synthetic_storage_acl_key`, puis insère directement en D1 trois
  utilisateurs (`alice`, `bob`, `dave`) avec des sessions non expirées. Le
  cookie reprend le format de la référence :
  `a_session_storage-acl = base64({"id","secret"})`. Un quatrième
  utilisateur (`eve`) et sa session vivent uniquement dans le projet
  `storage-acl-other`, pour le refus inter-projets.
- **Équipe** : `alice` est membre de `red` avec le rôle `admin`, `dave` avec
  le rôle `viewer` ; `bob` n’est pas membre. La vue
  `platform_team_role_grants` fournit `team:red`, `team:red/admin` et
  `team:red/viewer`.
- **Bucket ACL** : les permissions du bucket décident quand
  `fileSecurity=false`. `any` autorise l’invité, `users` tout compte connecté,
  `user:alice` la seule `alice`, `team:red` tous les membres et
  `team:red/admin` les seuls administrateurs de l’équipe. Les statuts suivent
  la référence : `401 user_unauthorized` pour une lecture de bucket refusée,
  `404 storage_file_not_found` pour un fichier non visible via ses propres
  permissions.
- **File ACL** : le bucket `acl-files` n’a aucune permission et
  `fileSecurity=true`. Chaque fichier porte ses propres `read`, `update` et
  `delete`. La liste `GET .../files` applique le même filtre : l’invité ne voit
  que les fichiers `read("any")`, `bob` ne voit pas `user:alice`, `dave`
  (viewer) ne voit pas `team:red/admin`, et `alice` (admin) voit tout ce
  qu’elle peut lire. Une lecture non autorisée renvoie `404`, une mutation non
  autorisée `401`, comme dans `StorageCustomClientTest`.
- **Identifiants refusés** : une clé inexistante, une clé valide d’un autre
  projet, une session expirée, une session d’un autre projet présentée sous
  le nom de cookie du projet courant et un cookie illisible sont tous refusés
  avant l’évaluation des ACL. Une clé d’un autre projet reste refusée même sur
  un bucket `read("any")`, où un invité sans credentials serait accepté.
- **Antivirus** : reste désactivé (`APP_STORAGE_ANTIVIRUS=disabled`,
  `antivirus=false` sur les buckets). Aucun scénario de quarantaine ou
  d’infection positive n’est couvert ; l’analyse antivirus n’est pas portée.
- **S3** : le gateway `/v1/s3` a son propre chemin d’implémentation et n’est
  pas exercé par cette preuve REST. Les ACL ci-dessus ne valent que pour
  `/v1/storage`.
- **Chiffrement et compression** : couverts par
  `storage-encryption-proof.md` (dont multipart + chiffrement + gzip et
  `Range` sur objet chiffré) et `storage-compression-proof.md`.

## Exécution

Construire le Worker, appliquer les migrations dans un état local vierge, puis
lancer la preuve Miniflare.

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-acl-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-acl-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-acl-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-acl-state/v3
```

## Matrice

| Bucket | Permissions | `guest` | `alice` | `bob` | `dave` |
|---|---|---|---|---|---|
| `acl-any` | read/create/update/delete `any` | 201/200/206/200/204 | — | — | — |
| `acl-users` | read/create/update/delete `users` | 401 | 200/200/204 | 200/206 | 200 |
| `acl-user` | read/create/update/delete `user:alice` | 401 | 200/201/200/204 | 401 | — |
| `acl-team` | read/create/update/delete `team:red` | 401 | 200/201/204 | 401 | 200 |
| `acl-team-role` | read `team:red/admin` | 401 | 200 | 401 | 401 |

| Fichier (`acl-files`, `fileSecurity`) | Permission | `guest` | `alice` | `bob` | `dave` |
|---|---|---|---|---|---|
| `file-any` | read/update/delete `any` | 200/200/204 | 200 | 200 | 200 |
| `file-users` | read `users` | 404 | 200 | 200 | 200 |
| `file-user` | read `user:alice` | 404 | 200 | 404 | — |
| `file-bob` | read `user:bob` | — | 404 | 200 | — |
| `file-team` | read `team:red` | 404 | 200 | 404 | 200 |
| `file-team-role` | read `team:red/admin` | — | 200 | 404 | 404 |
| `file-team-edit` | read/update/delete `team:red` | — | 200/200/204 | 401/401 | — |

| Scénario | Attendu |
|---|---|
| `bucket_any_matrix` | l’invité crée, lit, télécharge, découpe en `Range`, renomme et supprime dans `acl-any` |
| `bucket_users_matrix` | invité refusé (`401`), `alice`, `bob` et `dave` lisent ; `bob` découpe en `Range` ; `alice` renomme et `bob` supprime |
| `bucket_user_matrix` | `alice` seule lit, renomme et supprime ; `bob` et l’invité sont refusés |
| `bucket_team_matrix` | `alice` et `dave` lisent, `alice` crée, `bob` est refusé à la lecture et à la création |
| `bucket_team_role_matrix` | `alice` (`admin`) lit, `dave` (`viewer`) et `bob` sont refusés |
| `file_acl_matrix` | chaque rôle de fichier rend `200` ou `404` selon la matrice ci-dessus |
| `file_list_matrix` | les listes de l’invité, `bob`, `dave` et `alice` ne contiennent que les fichiers autorisés |
| `file_mutation_acl_matrix` | `bob` reçoit `401` en écriture, `alice` renomme et supprime, l’invité renomme et supprime son fichier `any` |
| `wrong_credential_and_cross_project_denied` | clé inconnue, clé d’un autre projet, session expirée, session d’un autre projet et cookie malformé sont refusés |

Sortie attendue :

```json
{"suite":"storage-acl-proof","scope":"candidate","status":"passed","scenarios":[...]}
```