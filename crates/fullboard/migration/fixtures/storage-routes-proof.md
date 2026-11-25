# Routes du stockage : contrat HTTP

Preuve locale des sémantiques de route Storage encore partielles : mise à jour
des buckets et fichiers, en-têtes de lecture, plages, pagination et `select`,
métadonnées de compression et de chiffrement, jetons de fichiers, cascade de
suppression, codes d’erreur, et refus documentés `zstd` / antivirus.

## Portée

Les quatorze déclarations HTTP de `Modules/Storage` sont servies. Deux limites
restent volontairement des `501 general_service_unsupported` :

- **compression `zstd`** : aucun codec natif dans le build Worker ;
- **antivirus** : aucun service de scan dans le déploiement.

Le plafond d’envoi en une seule requête (20 000 000 octets, `LIM-03`) et les
réécritures de métadonnées TIFF/HEIC/AVIF restent hors de ce lot ; ils sont
déjà couverts par `storage-upload-policy-proof.md`.

## Décisions

- **Mise à jour d’un bucket** : `PUT` est un remplacement avec les valeurs par
  défaut des paramètres, pas un patch. Un paramètre absent reprend donc son
  défaut (`maximumFileSize` = limite du plan, `compression` = `none`,
  `encryption` = `true`, `antivirus` = `true`, `transformations` = `true`,
  `fileSecurity` = `false`, `allowedFileExtensions` = `[]`). Un `null`
  explicite conserve la valeur courante pour `maximumFileSize`,
  `compression`, `encryption` et `stripMetadata` ; `description` et
  `stripMetadata` absents conservent aussi la valeur courante. Le nom reste
  obligatoire.
- **Mise à jour d’un fichier** : seuls `name` et `permissions` changent. Le
  `key` est recalculé comme `folder + name`, l’extension refusée répond
  `400 storage_file_type_unsupported` sans modifier le document, et une
  bucket absente répond `404 storage_bucket_not_found` avant le fichier.
- **`Content-Disposition`** : la forme ASCII de secours et `filename*=UTF-8''`
  reproduisent `Utopia\Response::setContentDisposition()` octet par octet. Un
  caractère UTF-8 multi-octets devient un seul `_` (octet de tête) ; les
  octets de continuation, de contrôle, `"`, `\` et `;` sont supprimés ; les
  caractères non réservés de RFC 3986 (`.`, `-`, `_`, `~`) ne sont pas
  pourcent-encodés. Une valeur dont la forme de secours est vide devient
  `download`.
- **Plages** : `Range` s’applique au clair après déchiffrement puis
  décompression. `bytes=0-` est accepté et borné à la fin du fichier,
  `bytes=900-5000` est borné à `999`, une plage ouverte au-delà de la taille,
  une unité inconnue ou une syntaxe sans tiret répondent
  `416 storage_invalid_range`. Les plages suffixées restent acceptées par ce
  port conformément à RFC 9110 ; la référence PHP les refuse, écart déjà
  couvert par les preuves compression/chiffrement.
- **Listes** : `limit`, `offset`, `total=false`, `orderAsc`/`orderDesc`,
  curseurs, filtres d’attributs et `search` sont servis par le plan de
  requête D1. `select` n’a pas de validateur dans la référence pour les
  buckets et fichiers : la réponse est donc `400 general_query_invalid`, pas
  le `501` du plan de requête générique.
- **Aperçus** : le budget de pixels passe de 32 Mio à **64 Mio**
  (`preview.rs`, `PIXEL_BUDGET`), ce qui accepte un PNG RGB 2500 × 2500
  (43,75 Mio décodés) tout en restant sous les 128 Mio d’un isolate Worker.
  La référence autorise 576 Mio / 50 000 × 50 000 ; le plafond Worker reste
  donc plus bas et documenté ici. Le `Cache-Control` d’aperçu reprend
  `private, max-age=2592000`.
- **HEIC** : le build n’a pas d’encodeur HEVC. Une entrée HEIC réelle répond
  `400 storage_file_type_unsupported` avec `HEIC input is not available`. Une
  image décodable portant un nom `.heic` est rendue en JPEG au lieu de tenter
  un encodage HEIC impossible ; `output=heic` répond la même erreur typée.
  Une image tronquée répond `400 storage_file_type_unsupported` (type
  `ImageException` de la référence), jamais `500`.
- **Compression et chiffrement** : `sizeOriginal` et `signature` décrivent le
  clair ; `sizeActual` décrit les octets R2 ; `compression` et `encryption`
  sont toujours présents. Le déclencheur D1 reporte `sizeActual` dans le
  `totalSize` du bucket. Un objet `zstd` importé est refusé en lecture, `view`
  et aperçu avec `501` et un message qui nomme `zstd`.
- **Jetons** : `POST /tokens/buckets/:bucketId/files/:fileId` crée un JWT,
  `GET`/liste le relisent, `PATCH` change `expire`, `DELETE` révoque. Un jeton
  expiré côté D1 est refusé même si son JWT est encore valide ; la révocation
  supprime la ligne et le rejeu répond `401`.
- **Suppression de bucket** : la cascade D1 supprime les lignes de fichiers et
  le déclencheur de nettoyage inscrit la clé R2 dans `platform_storage_gc`.
  Le collecteur possède la suppression différée de l’objet.
- **Statuts** : doublon de bucket ou de fichier `409`, bucket ou fichier
  absent `404`, identifiant invalide `400`, taille hors limite `400`
  (`message: File size not allowed`), extension ou type refusé `400`,
  aperçu désactivé `403`, plage invalide `416`, curseur inconnu `400`.

## Exécution

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-routes-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-routes-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-routes-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-routes-state/v3
```

Sortie attendue :

```json
{"suite":"storage-routes-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

| Scénario | Attendu |
|---|---|
| `bucket_update_nulls_and_defaults` | `null` conserve taille/compression/chiffrement/metadata ; un paramètre absent reprend son défaut ; le nom vide ou `enabled:"false"` répond `400` |
| `file_update_name_permissions_and_extension` | renommage et permissions, `key` recalculé, extension refusée sans mutation, bucket absent `404` |
| `content_disposition_fallback_and_rawurlencode` | `café "report"\;.html` donne `caf_ report.html` + `filename*=UTF-8''caf%C3%A9%20%22report%22%5C%3B.html` ; `";\` donne `download` |
| `range_status_and_clamping` | `206` borné pour les plages valides, `416 storage_invalid_range` pour les plages invalides |
| `preview_budget_heic_truncated_and_policy` | PNG 2500 × 2500 accepté, `Cache-Control` 30 jours, HEIC et PNG tronqué en `400` typé, `output=heic` en `400`, transformations désactivées en `403` |
| `compression_and_encryption_metadata` | `gzip` réduit `sizeActual`, chiffrement ajoute l’enveloppe, R2 n’est pas le clair, `totalSize` suit `sizeActual` |
| `zstd_refused_on_upload_read_and_preview` | envoi `zstd` `501` sans ligne D1 ; objet importé `501` en lecture/view/aperçu |
| `bucket_delete_cascades_and_queues_gc` | `204`, bucket `404`, lignes fichiers supprimées, clé R2 dans la file GC |
| `file_token_create_list_update_expiry_and_revoke` | création/lecture/liste, `expire` mis à jour, accès anonyme par jeton, expiration D1 `401`, révocation `404` puis rejeu `401` |
| `route_status_codes_and_limits` | `409` doublons, `404` absents, `400` identifiants/tailles/extensions/curseur, `400 storage_file_empty` sans fichier |
| `antivirus_enabled_is_a_documented_501` | second runtime avec `APP_STORAGE_ANTIVIRUS=enabled` : envoi `501` sans ligne D1, sonde santé `500` |

## Matrice de contrats

| Contrat | État | Preuve |
|---|---|---|
| `POST /v1/storage/buckets` | fermé | `bucket_update_nulls_and_defaults`, `route_status_codes_and_limits` |
| `GET /v1/storage/buckets` | fermé | `bucket_update_nulls_and_defaults`, pagination et `select` dans `storage-pagination-proof.mjs` |
| `GET /v1/storage/buckets/:bucketId` | fermé | `bucket_update_nulls_and_defaults`, `route_status_codes_and_limits` |
| `PUT /v1/storage/buckets/:bucketId` | fermé | `bucket_update_nulls_and_defaults` |
| `DELETE /v1/storage/buckets/:bucketId` | fermé | `bucket_delete_cascades_and_queues_gc` |
| `POST /v1/storage/buckets/:bucketId/files` | fermé hors `zstd`/antivirus | `compression_and_encryption_metadata`, `route_status_codes_and_limits`, `zstd…`, `antivirus…` |
| `GET /v1/storage/buckets/:bucketId/files` | fermé | `file_update_name_permissions_and_extension`, pagination et `select` |
| `GET /v1/storage/buckets/:bucketId/files/:fileId` | fermé | `file_update_name_permissions_and_extension`, `zstd_refused…` |
| `PUT /v1/storage/buckets/:bucketId/files/:fileId` | fermé | `file_update_name_permissions_and_extension` |
| `DELETE /v1/storage/buckets/:bucketId/files/:fileId` | fermé | `route_status_codes_and_limits`, `bucket_delete_cascades_and_queues_gc` |
| `GET /v1/storage/buckets/:bucketId/files/:fileId/download` | fermé | `content_disposition…`, `range_status_and_clamping`, `compression_and_encryption_metadata` |
| `GET /v1/storage/buckets/:bucketId/files/:fileId/view` | fermé | `range_status_and_clamping`, `compression_and_encryption_metadata` |
| `GET /v1/storage/buckets/:bucketId/files/:fileId/preview` | fermé hors `zstd` | `preview_budget_heic_truncated_and_policy`, `zstd_refused…` |

## Limites restantes

- `zstd` et antivirus restent des `501` documentés ; aucun scénario de scan
  positif ou d’encodage `zstd` n’est revendiqué.
- Le budget d’aperçu Worker (64 Mio) est inférieur à la limite de référence
  (576 Mio). Les images au-delà répondent `400 storage_image_resolution_exceeded`.
- `search` sur la description d’un bucket n’est pas couvert par le champ de
  recherche D1 des buckets (`catalog_search_fields` ne lit que l’id et le
  nom) ; ce point est hors des fichiers Storage et reste au registre.
- Les filtres de liste `chunksTotal`, `chunksUploaded`, `antivirus`,
  `transformations` et `stripMetadata` ne sont pas déclarés dans
  `Field::parse` ; ils restent hors des fichiers Storage.
- Le cache d’aperçu côté serveur (`x-appwrite-cache`) n’est pas porté : la
  preuve vérifie l’en-tête `Cache-Control`, pas un hit de cache.