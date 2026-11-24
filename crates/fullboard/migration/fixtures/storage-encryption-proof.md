# Chiffrement des fichiers du stockage

Preuve locale du chiffrement au repos demandé par la politique d’un bucket :
enveloppe identique à la référence, téléchargements, `Range`, aperçus, `push`,
envois en plusieurs morceaux, compression, et changement de politique sur un
objet déjà stocké.

## Décisions

- **Algorithme** : `aes-256-gcm-segmented`, l’enveloppe de
  `Utopia\Storage\Cipher`. Le clair est découpé en segments de 64 Kio ; chaque
  segment est stocké `nonce (12) | chiffré | tag (16)` et authentifié avec
  `version (1) | index du segment (u64 big endian) | dernier (1)`, exactement
  `pack('CJC', 1, $index, $last)`. Un segment ne peut donc être déplacé,
  réordonné ni tronqué sans échouer à l’authentification.
- **Clé de fichier** : chaque fichier reçoit 32 octets aléatoires, enveloppés
  avec `_APP_OPENSSL_KEY_V{version}` (son SHA-256) en AES-256-GCM et
  `additionalData = "aes-256-gcm-segmented"`, puis encodés en base64. La clé
  enveloppée vit à côté de l’objet, jamais dans le modèle renvoyé par l’API.
- **Métadonnées de l’objet** : l’enveloppe est écrite dans les métadonnées
  personnalisées R2 — `open-ssl-cipher`, `open-ssl-key`, `open-ssl-version` —
  qui reprennent `openSSLCipher` et `metadata.encryption` de la référence. Un
  objet est chiffré si et seulement si ses propres métadonnées portent
  l’enveloppe ; un objet sans enveloppe est servi tel quel. Les fichiers
  importés et ceux écrits avant ce chemin restent donc lisibles, et un
  changement de politique sur le bucket ne réécrit ni ne relit autrement les
  anciens objets.
- **Ordre** : la référence supprime les métadonnées, puis compresse, puis
  chiffre. Cette preuve applique le même ordre : `stripMetadata` →
  `gzip` → `aes-256-gcm-segmented`. La lecture inverse : déchiffrer, puis
  décompresser. Un objet compressé et chiffré se déchiffre donc en un flux
  gzip valide, jamais en clair directement.
- **Mesures** : `sizeOriginal` et `signature` (MD5) décrivent toujours le
  clair ; `sizeActual` décrit l’objet stocké, soit
  `taille + segments × 28` octets. Le déclencheur D1 reporte ce `sizeActual`
  dans le `totalSize` du bucket, qui compte donc la représentation chiffrée.
  Le `Content-Type` R2 et le `mimeType` D1 ne changent pas.
- **Multipart** : l’enveloppe est créée avant le premier morceau et stockée
  enveloppée dans D1. Chaque morceau est chiffré avec cette même clé avant
  `upload_part` ; l’objet assemblé est donc déjà chiffré, et aucun morceau ni
  objet final n’est écrit en clair. Si la politique demande `gzip`, la
  finalisation déchiffre l’objet assemblé en mémoire, le compresse, puis le
  réchiffre avec la même enveloppe avant l’unique réécriture. `sizeActual` et
  `encryption` sont mis à jour dans la même écriture qui passe la ligne en
  `ready`.
- **Lecture** : `download`, `view`, `preview` et `push` partagent le même
  chemin. Sans `Range`, l’objet est déchiffré puis, si besoin, décompressé ;
  la taille obtenue doit correspondre à `sizeOriginal`, sinon la réponse est
  `500 general_server_error` plutôt que des octets incohérents. Avec `Range`,
  seuls les segments couverts sont lus à leur décalage chiffré
  (`index × (65536 + 28)`), déchiffrés, puis la tranche claire est renvoyée :
  `Content-Range` et `Content-Length` décrivent le clair.
- **Clé absente ou factice** : si le bucket demande le chiffrement et que
  `_APP_OPENSSL_KEY_V{version}` manque, est vide ou vaut le placeholder
  `your-secret-key` livré par défaut, l’envoi répond
  `500 general_server_error` avec le message de la référence
  (`Encryption key is not configured…`) au lieu d’écrire en clair. La même
  vérification a lieu au dernier morceau d’un envoi multipart. La preuve
  redémarre Miniflare avec `_APP_OPENSSL_KEY_V1=your-secret-key` sur le même
  état D1/R2 et vérifie qu’aucune ligne n’est créée.
- **Authentification** : AES-256-GCM vient de Web Crypto (`crypto.subtle`),
  la primitive déjà disponible dans le runtime, donc aucune dépendance native
  n’est ajoutée. Une enveloppe ou un segment corrompu échoue à
  l’authentification et répond `500 general_server_error`.

## Limites

- Un téléchargement complet d’un objet chiffré est déchiffré en mémoire ; un
  `Range` ne lit et ne déchiffre que les segments demandés. Les objets
  compressés étaient déjà lus en entier pour pouvoir adresser le clair.
- `zstd` reste non porté : l’envoi répond `501` avant tout stockage, comme
  pour la compression seule.
- La clé d’instance est résolue par version : un objet écrit sous
  `_APP_OPENSSL_KEY_V1` se lit encore après rotation tant que cette version
  reste configurée.
- `zstd` reste non porté : aucun codec pur Rust du projet ne l’encode, et une
  dépendance native (`zstd-sys`) n’est pas ajoutée. L’envoi répond
  `501 general_service_unsupported`, avec un message qui nomme `zstd`, sans
  ligne D1 ni objet R2.
- L’antivirus reste désactivé (`APP_STORAGE_ANTIVIRUS=disabled`) : le probe
  `/v1/health/anti-virus` renvoie `{"status":"disabled","version":""}`, et un
  bucket qui enregistre `antivirus=true` accepte l’envoi car aucune analyse
  n’est lancée. Aucun scénario positif de quarantaine ou d’infection n’est
  couvert ; l’analyse antivirus n’est pas portée.
- Le gateway S3 `/v1/s3` n’est pas exercé par cette preuve ; il a son propre
  chemin d’implémentation.
- La matrice ACL (buckets et fichiers) et les refus d’identifiants sont
  couverts par `storage-acl-proof.md` ; cette preuve vérifie seulement qu’un
  objet chiffré refuse une clé d’un autre projet, une clé inconnue et l’accès
  anonyme.

## Exécution

Construire le Worker, appliquer les migrations dans un état local vierge, puis
lancer la preuve Miniflare.

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-encryption-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-encryption-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-encryption-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-encryption-state/v3
```

La preuve crée les projets `storage-encryption` et
`storage-encryption-other`, leurs clés synthétiques
`standard_synthetic_storage_encryption_key` et
`standard_synthetic_storage_encryption_other_key`, puis les buckets suivants :

| Bucket | Politique |
|---|---|
| `sealed` | `encryption=true`, `compression=none`, `antivirus=false` |
| `packed` | `encryption=true`, `compression=gzip`, `antivirus=false` |
| `switching` | `encryption=true`, puis `false`, puis `true` |
| `zstd-sealed` | `encryption=true`, `compression=zstd` |
| `scan-disabled` | `encryption=false`, `compression=none`, `antivirus=true` |
| `placeholder-sealed` | `encryption=true`, créé avec `_APP_OPENSSL_KEY_V1=your-secret-key` |

| Scénario | Attendu |
|---|---|
| `encrypted_upload_sizes_signature_and_envelope` | L’objet R2 n’est pas le clair, `sizeActual = clair + segments × 28`, `signature` = MD5 du clair, et la clé enveloppée se déchiffre en Node avec l’AAD `pack('CJC')` pour retrouver le clair |
| `download_view_and_model` | `download` et `view` renvoient le clair complet ; le modèle dit `encryption=true` et le bon `sizeActual` |
| `encrypted_ranges_are_plaintext` | `Range` dans un segment, à cheval sur deux segments, suffixe et ouvert renvoient `206` avec le bon `Content-Range` et la tranche claire |
| `push_and_push_range` | le JWT `push` renvoie le clair complet puis une tranche correcte |
| `multipart_encrypted_after_assembly` | avant le dernier morceau, la clé R2 n’est pas un objet lisible ; deux morceaux de 5 Mo + 1 Kio donnent un objet chiffré une seule fois, de taille `clair + segments × 28`, signature claire, `Range` correct à la frontière des morceaux |
| `multipart_compression_and_encryption` | deux morceaux sur le bucket `gzip` sont chiffrés individuellement puis l’assemblage est déchiffré, compressé et réchiffré ; le déchiffrement rend un flux gzip, la décompression rend l’assemblage, `sizeActual` chiffre la taille compressée, `view` et `Range` rendent le clair |
| `wrong_credential_and_cross_project_denied` | une clé d’un autre projet, une clé inconnue et l’accès anonyme à un fichier chiffré répondent `401 user_unauthorized` |
| `zstd_unsupported_and_antivirus_disabled` | un envoi vers `compression=zstd` répond `501 general_service_unsupported` avec un message qui nomme `zstd` et ne crée aucune ligne D1 (le fichier reste introuvable en `404`) ; `/v1/health/anti-virus` répond `{"status":"disabled","version":""}`, un bucket `antivirus=true` est accepté sans analyse et stocke les octets tels quels, sans enveloppe de chiffrement |
| `placeholder_key_rejected` | après redémarrage avec `_APP_OPENSSL_KEY_V1=your-secret-key`, l’envoi simple et le premier morceau multipart répondent `500 general_server_error` avec `Encryption key is not configured… _APP_OPENSSL_KEY_V1`, et aucune ligne D1 n’est créée |
| `compression_then_encryption` | le déchiffrement de l’objet donne un flux gzip (magie `1f 8b`) dont la décompression rend le clair ; `sizeActual` chiffre la taille compressée ; `view`, `Range` et `preview` rendent le clair |
| `policy_change_keeps_old_objects` | après `encryption=false`, l’objet chiffré se lit encore ; le nouvel objet est stocké en clair sans enveloppe ; après retour à `true`, l’objet clair se lit encore et le suivant est chiffré |
| `bucket_total_size_follows_size_actual` | `totalSize` de chaque bucket est la somme des `sizeActual` stockés, chiffrés comme clairs |

Sortie attendue :

```json
{"suite":"storage-encryption-proof","scope":"candidate","status":"passed","scenarios":[...]}
```