# Pagination et séquences du stockage

Preuve locale des séquences importées pour les buckets, fichiers et tokens,
du filtre de permission de la liste des buckets, et de la compensation d’un
échec D1 après l’écriture R2.

## Décisions

- **Séquences** : les listes Storage projettent
  `coalesce(source_sequence, rowid)` comme `sequence`. Un bucket, fichier ou
  token importé garde donc le `$sequence` de la référence pour l’ordre par
  défaut, `orderAsc("$sequence")`, `equal("$sequence", …)` et les curseurs,
  même si le `rowid` local a changé. Le token importé porte sa séquence dans
  `platform_file_tokens.source_sequence` (migration `0136`).
- **Curseur** : `cursorAfter` résout le document par `$id`, lit la valeur
  ordonnée (`sequence`) puis continue après elle. La preuve fixe des valeurs
  hors ordre de `rowid` et vérifie l’ordre, le filtre `$sequence` et la page
  suivante pour les trois catalogues.
- **Bucket caché** : la liste applique la permission `read` du bucket avant
  la page et le `total`, comme la lecture de collection de la référence. Une
  clé API bypasse les ACL (comportement de la clé applicative) ; la preuve
  exécute aussi la branche non-bypass avec le rôle `users` et vérifie qu’un
  bucket sans `read("users")` est absent de la page et du count.
- **Pages** : `limit`, `offset`, `total=false`, `orderDesc` et `search` sont
  rejoués sur les buckets et les fichiers ; le total reste celui de la source
  filtrée, pas celui de la page. `select` n’a pas de validateur dans la
  référence : les deux listes répondent `400 general_query_invalid` au lieu
  du `501` générique du plan de requête D1.
- **Objet orphelin** : `abandon` supprime la réservation, inscrit explicitement
  l’objet dans `platform_storage_gc` avec un délai de grâce, puis supprime
  l’objet R2. Un échec D1 injecté entre le `put` et le passage en `ready` doit
  donc laisser : aucune ligne de fichier, une ligne GC future et aucun objet
  lisible à la clé d’objet. Le trigger de suppression reste une seconde barrière.
- **Antivirus** : désactivé dans ce profil ; non concerné par cette preuve.

## Exécution

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-pagination-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-pagination-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-pagination-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-pagination-state/v3
```

Sortie attendue :

```json
{"suite":"storage-pagination-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

| Scénario | Attendu |
|---|---|
| `bucket_imported_sequence_order_filter_and_cursor` | ordre `seq-b, seq-c, seq-a`, filtre `$sequence=20` sur `seq-c`, curseur après `seq-b` vers `seq-c, seq-a` |
| `bucket_page_limit_offset_total_order_search_and_select` | `limit=2&offset=1` sur `seq-c, seq-a` ; `total=false` renvoie 0 ; `orderDesc` renvoie `hidden-bucket, seq-a, seq-c, seq-b` ; `search=seq-a` ne renvoie que `seq-a` ; `select` répond `400 general_query_invalid` |
| `file_imported_sequence_order_filter_and_cursor` | mêmes contrôles sur les fichiers du bucket |
| `file_page_limit_offset_total_order_filter_and_select` | `limit=2&offset=1` sur `file-c, file-a` ; `total=false` renvoie 0 ; filtre `mimeType` et `orderDesc(name)` ; `select` répond `400 general_query_invalid` |
| `token_imported_sequence_order_filter` | mêmes contrôles sur les tokens ; `accessedAt=""` et pas de `resourceInternalId` dans la réponse |
| `hidden_bucket_permission_filter_and_total` | la clé voit le bucket caché (bypass), le rôle `users` ne le voit ni dans la page ni dans le count |
| `post_put_d1_failure_leaves_no_orphan` | échec `ready` injecté : aucune ligne fichier, ligne GC avec échéance future, objet R2 absent |