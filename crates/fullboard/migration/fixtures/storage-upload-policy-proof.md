# Politique d’envoi du stockage

Preuve locale des règles appliquées à l’envoi d’un fichier quand le bucket
demande la suppression des métadonnées ou reçoit un SVG.

## Décisions

- **Métadonnées** : les conteneurs sont réécrits sans décoder ni réencoder les
  pixels. Les segments JPEG `APP1` (EXIF/XMP), `APP3` à `APP13`, `APP15` et
  `COM` sont retirés. `APP0` (JFIF), `APP2` (profil ICC) et `APP14` (Adobe)
  sont conservés. Pour ne pas perdre l’orientation, un `APP1` minimal ne
  contenant que la balise `Orientation` est réinséré. Les chunks PNG `tEXt`,
  `zTXt`, `iTXt`, `tIME` et `eXIf` sont retirés, l’orientation `eXIf` étant
  réécrite seule. Les chunks WebP `EXIF` et `XMP ` sont retirés et les bits
  correspondants de `VP8X` sont effacés. Les commentaires GIF et l’extension
  applicative XMP sont retirés. Le type MIME et les pixels restent identiques,
  ce qu’un réencodage JPEG n’aurait pas garanti.
- **Formats non pris en charge** : AVIF, HEIC et TIFF stockent leur Exif dans
  un graphe ISO BMFF ou des tags IFD ; le retirer sans analyseur dédié
  casserait le conteneur. Sous `stripMetadata=true`, ces formats répondent
  donc `501 general_service_unsupported` au lieu de conserver silencieusement
  les métadonnées, et aucune ligne D1 n’est créée.
- **SVG** : le document est reconstruit à partir d’une liste blanche
  d’éléments SVG inertes. Les scripts, gestionnaires `on*`, styles, animations,
  `foreignObject`, images, liens et références externes sont supprimés avec
  leur sous-arbre. Seuls les `href`/`xlink:href` internes (`#id`) survivent.
  Un DTD, une entité non prédéfinie, un PI opaque, des balises mal formées ou
  des attributs non quotés font rejeter l’envoi avec `storage_invalid_file`.
  La détection parcourt le document entier (un prologue de 4 Kio ne cache plus
  `<svg>`) et un nom `.svg` force l’assainisseur même si le sniff ne voit que
  du texte. Les doublons d’attributs sont vérifiés avec une table de hachage
  et un élément est refusé au-delà de 1 024 attributs. Un SVG envoyé en
  plusieurs morceaux est refusé : il ne peut être assaini qu’après assemblage.
  Pour la même raison, une image de 20 Mo ou moins envoyée avec
  `Content-Range` est refusée quand `stripMetadata` est actif ; au-delà de
  20 Mo, la référence ne supprime pas les métadonnées et l’envoi reste accepté.
- **Cohérence** : `sizeOriginal`, `sizeActual` et `signature` décrivent les
  octets réellement stockés dans R2. La réponse D1, l’objet R2 et ces trois
  champs sont vérifiés ensemble.
- **Compression** : `gzip` est couvert par
  `storage-compression-proof.md` (envoi, `download`, `view`, `preview`,
  `push`, `Range` et multipart). `zstd` reste hors périmètre faute de codec
  dans le Worker et répond `501 general_service_unsupported`. Ce fichier ne
  crée que des buckets `compression=none`.
- **Antivirus** : reste désactivé (`APP_STORAGE_ANTIVIRUS=disabled`,
  `antivirus=false`). Aucun scénario positif de quarantaine ou d’infection
  n’est couvert ; l’analyse antivirus n’est pas portée.

## Exécution

Construire le Worker, appliquer les migrations dans un état local vierge, puis
lancer la preuve Miniflare.

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-storage-policy-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-storage-policy-state

cd ../../..
node crates/fullboard/migration/fixtures/storage-upload-policy-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-storage-policy-state/v3
```

La preuve crée le projet `storage-policy`, sa clé synthétique
`standard_synthetic_storage_policy_key` et le bucket `policy`
(`stripMetadata=true`, `encryption=false`, `antivirus=false`,
`compression=none`). Elle envoie les fixtures suivantes et relit D1 puis R2.

| Scénario | Fixture | Attendu |
|---|---|---|
| `metadata_stripped_jpeg` | `storage-policy-tagged.jpg` | `APP1` EXIF/XMP et `APP13` retirés, orientation 6 conservée, données de scan identiques octet pour octet, taille 359 |
| `metadata_stripped_png` | `storage-policy-metadata.png` | `tEXt` retiré, autres chunks identiques, taille 74 |
| `metadata_stripped_gif` | `storage-policy-comment.gif` | commentaire retiré, bloc image identique, taille 34 |
| `metadata_stripped_webp` | `storage-policy-metadata.webp` | chunk `EXIF` retiré, autres chunks identiques, taille 3508 |
| `metadata_unsupported_formats_rejected` | en-têtes HEIC, AVIF et TIFF synthétiques | `501 general_service_unsupported`, message de suppression de métadonnées, aucune ligne D1 |
| `unsafe_svg_sanitized` | `storage-policy-hostile.svg` | `<script>`, `onload`, `onclick`, `javascript:`, `<a>`, `<style>`, `<image>`, `url(http…)` et `example.com` absents, `<rect>` conservé, taille 263 |
| `safe_svg_sanitized` | `storage-policy-safe.svg` | gradient, `url(#g)`, chemin et texte conservés, taille 361 |
| `svg_full_document_scan` | SVG avec 4 Kio de prologue puis `<script>` | le script est retiré, `<rect>` survit, le commentaire disparaît |
| `svg_attribute_bound` | SVG avec 10 000 attributs | `400 storage_invalid_file`, aucune ligne D1 |
| `unsafe_xml_rejected` | `storage-policy-doctype.svg` | 400 `storage_invalid_file`, aucune ligne D1 |
| `invalid_image_kept_unchanged` | `storage-policy-invalid.png` | CRC PNG invalide : comme la référence (`stripMetadata()` attrape l’échec et renvoie `null`), 201 et octets stockés inchangés ; décision 4 de `docs/product-decisions.md` |
| `plain_text_unchanged` | `storage-policy-note.txt` | MIME `text/plain`, octets identiques, taille 25 |
| `d1_r2_size_and_signature_consistency` | tous les fichiers acceptés | D1 `sizeOriginal`/`sizeActual`/`signature` égaux aux octets R2, `totalSize` du bucket égal à la somme des `sizeActual` |

Sortie attendue :

```json
{"suite":"storage-upload-policy-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

## Scénario HTTP

`scenarios/storage-upload-policy.json` reprend les mêmes requêtes avec les
tailles et signatures attendues. Il suppose le projet `storage-policy`, la clé
`standard_synthetic_storage_policy_key` (scopes `files.read`, `files.write`,
`buckets.read`, `buckets.write`) et le bucket `policy` déjà créés. Le harnais
`parity_http` ne l’inclut pas encore : son manifeste est figé séparément.