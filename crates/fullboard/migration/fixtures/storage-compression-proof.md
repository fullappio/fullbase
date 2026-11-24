# Compression des fichiers du stockage

Preuve locale de la compression demandée par la politique d’un bucket :
envoi, relecture complète, `Range`, aperçu, `push` et fichiers assemblés en
plusieurs morceaux.

## Décisions

- **Algorithmes** : `gzip` est stocké et relu avec `flate2`, comme le
  `gzencode`/`gzdecode` de la référence. `zstd` demanderait une dépendance
  native (`zstd-sys`) absente du Worker : l’envoi d’un fichier qui serait
  compressé répond `501 general_service_unsupported`, sans créer de ligne D1.
  Un objet `zstd` déjà stocké (seulement possible par import) répond la même
  erreur à la lecture plutôt que d’être servi brut.
- **Mesures** : `signature` et `sizeOriginal` décrivent le texte en clair
  (après suppression des métadonnées et assainissement SVG), `sizeActual`
  décrit les octets réellement écrits dans R2. Le `Content-Type` R2 et le
  `mimeType` D1 restent ceux du fichier d’origine : la compression ne change
  ni le nom ni le type.
- **Seuil** : comme la référence (`APP_STORAGE_READ_BUFFER`), la compression
  est ignorée au-delà de 20 Mo. Un envoi en un seul morceau de plus de 20 Mo
  passe déjà par le chemin multipart, qui n’est donc jamais compressé.
- **Multipart** : les morceaux sont stockés tels quels. Quand le dernier
  morceau complète un fichier de 20 Mo ou moins, l’objet assemblé est relu,
  compressé une fois, réécrit dans R2, puis `sizeActual` et `compression` sont
  mis à jour. La signature est calculée sur le texte en clair avant cette
  réécriture.
- **Lecture** : `download`, `view`, `preview` et `push` partagent le même
  chemin. Pour un objet compressé, le corps entier est lu puis décompressé
  avant d’appliquer la sémantique HTTP : `Content-Length`, `Content-Range` et
  `sizeOriginal` décrivent le texte en clair, et un `Range` découpe les octets
  décompressés. Un corps dont la taille décompressée ne correspond pas à
  `sizeOriginal` répond `500 general_server_error` au lieu de servir des
  octets incohérents. Un bucket `none` garde le chemin R2 natif, y compris le
  `Range` direct.
- **Antivirus** : reste désactivé (`APP_STORAGE_ANTIVIRUS=disabled`) ;
  `/v1/health/anti-virus` répond `{"status":"disabled","version":""}` et un
  bucket qui enregistre `antivirus=true` accepte l’envoi sans analyse. Aucun
  scénario positif de quarantaine ou d’infection n’est couvert ; l’analyse
  antivirus n’est pas portée.
- **S3 et ACL** : le gateway `/v1/s3` n’est pas exercé ici, et la matrice ACL
  est couverte par `storage-acl-proof.md`.

## Exécution

Construire le Worker, appliquer les migrations dans un état local vierge, puis
lancer la preuve Miniflare.

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-compression-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-compression-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-compression-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-compression-state/v3
```

La preuve crée le projet `storage-compression`, sa clé synthétique
`standard_synthetic_storage_compression_key` et trois buckets :

| Bucket | Politique |
|---|---|
| `compressed` | `compression=gzip`, `encryption=false`, `antivirus=false` |
| `plain` | `compression=none` |
| `zstd-bucket` | `compression=zstd` |
| `scan-disabled` | `compression=none`, `antivirus=true` |

| Scénario | Attendu |
|---|---|
| `upload_gzip_sizes_and_signature` | La réponse dit `gzip`, `sizeOriginal` = taille claire, `sizeActual` = taille R2, `signature` = MD5 clair, MIME et nom inchangés ; les octets R2 sont un flux gzip qui se décompresse à l’identique |
| `download_full_body` | `download` renvoie le texte clair complet, `Content-Length` = `sizeOriginal` |
| `view_full_body` | `view` renvoie le texte clair complet |
| `download_range_over_gzip` | `Range: bytes=13-42` renvoie `206`, le bon `Content-Range` et la tranche claire |
| `view_range_over_gzip` | un `Range` suffixe découpe aussi le texte clair |
| `push_and_push_range` | le JWT `push` renvoie le corps complet puis une tranche correcte, avec `Cache-Control: private, max-age=3888000` |
| `preview_after_decompression` | l’aperçu d’un PNG compressé est un PNG valide, et `view` renvoie le PNG d’origine |
| `multipart_gzip_after_assembly` | deux morceaux de 5 Mo + 1 Ko donnent un objet gzip unique, `sizeActual` compressé, signature claire et `Range` correct |
| `zstd_unsupported` | l’envoi répond `501 general_service_unsupported` avec `code: 501` et un message qui nomme `zstd` ; aucune ligne D1 et le fichier reste `404` |
| `antivirus_disabled_probe_and_state` | `/v1/health/anti-virus` répond `{"status":"disabled","version":""}`, le bucket `compressed` expose `antivirus=false`, et `scan-disabled` (`antivirus=true`) accepte l’envoi sans analyse et stocke les octets inchangés |
| `none_unchanged` | le bucket `none` stocke et sert les octets inchangés, avec `Range` natif |
| `bucket_total_size_follows_size_actual` | `totalSize` du bucket `compressed` = somme des `sizeActual` compressés |

Sortie attendue :

```json
{"suite":"storage-compression-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

## Scénario HTTP

`scenarios/storage-compression.json` reprend l’envoi gzip, le téléchargement
complet et un `Range` avec les tailles, signatures et empreintes attendues. Il
suppose le projet `storage-compression`, la clé
`standard_synthetic_storage_compression_key` (scopes `files.read`,
`files.write`, `buckets.read`, `buckets.write`) et le bucket `compressed`
(`compression=gzip`, `encryption=false`, `antivirus=false`) déjà créés. Comme
pour `storage-upload-policy.json`, le manifeste de `parity_http` est figé
séparément et n’inclut pas encore ce fichier ; `sizeActual` est volontairement
absent des attentes, car la taille gzip diffère entre `zlib` et `flate2` même
si le contenu décompressé est identique.