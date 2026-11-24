# API vidéos

Surface `/v1/videos` portée dans `crates/fullboard/worker/src/videos.rs` et ses
sous-modules. Les lignes vivent dans D1, les artefacts importés dans R2.

## Routes

| Méthode | Chemin | Statut de succès |
|---|---|---|
| `POST` | `/v1/videos` | `201` |
| `GET` | `/v1/videos` | `200` |
| `GET` | `/v1/videos/codecs` | `200` |
| `GET` | `/v1/videos/:videoId` | `200` |
| `PUT` | `/v1/videos/:videoId` | `200` |
| `DELETE` | `/v1/videos/:videoId` | `204` |
| `POST` | `/v1/videos/:videoId/renditions` | `202` |
| `GET` | `/v1/videos/:videoId/renditions` | `200` |
| `GET` | `/v1/videos/:videoId/renditions/:renditionId` | `200` |
| `DELETE` | `/v1/videos/:videoId/renditions/:renditionId` | `204` |
| `POST` | `/v1/videos/:videoId/captions` | `201` |
| `GET` | `/v1/videos/:videoId/captions` | `200` |
| `PATCH` | `/v1/videos/:videoId/captions/:captionId` | `200` |
| `DELETE` | `/v1/videos/:videoId/captions/:captionId` | `204` |
| `GET` | `/v1/videos/:videoId/timelines` | `200` |
| `GET` | `/v1/videos/:videoId/thumbnails/:thumbnailId` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/hls/master.m3u8` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/dash/master.mpd` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/cmaf/master.m3u8` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/cmaf/master.mpd` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/{hls,cmaf}/renditions/:renditionId/streams/:streamId/playlist.m3u8` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/:output/renditions/:renditionId/segments/:segmentId` | `200`/`206` |
| `GET` | `/v1/videos/:videoId/outputs/:output/captions/:captionId/manifest` | `200` |
| `GET` | `/v1/videos/:videoId/outputs/:output/captions/:captionId/segments/:segmentId` | `200` |

Les routes de lecture demandent `videos.read`; les écritures
`videos.write`; les routes de lecture multimédia acceptent `videos.play` ou
`videos.read`. Les clés API portent ces scopes explicitement. Les sessions
authentifiées ont les trois; les invités n'ont que `videos.play`, puis le ACL
du document vidéo décide.

## Modèles et états

Les réponses reprennent les modèles PHP `Video`, `VideoRendition`,
`VideoCaption` et `VideoCodec`, avec `$id`, `$createdAt`, `$updatedAt`,
`$permissions` pour la vidéo, et les champs de profil (format, durée, largeur,
hauteur, codecs, bitrates, `timelineStatus`/`timelineError`).

| Ressource | États |
|---|---|
| Vidéo (`timelineStatus`) | `pending`, `started`, `ready`, `skipped`, `error` |
| Rendition | `pending`, `started`, `ended`, `ready`, `error`, `aborted` |
| Caption | `pending`, `started`, `ready`, `error`, `aborted` |

Une création reste dans son état de file (`timelineStatus: pending`,
rendition/caption `pending`) : aucun transcodage n'est exécuté dans ce
déploiement. La suppression d'une vidéo ou d'une rendition est refusée en
`409` quand une rendition est `started`/`ended` dans la fenêtre de rétention
(`_APP_MAINTENANCE_RETENTION_RENDITION`, 12 h par défaut), et une caption
`started` récente répond `409 video_caption_in_progress`. Les lignes importées
`ready` sont servies normalement.

## Artefacts R2

La liaison disponible est `FILES`. Les artefacts importés doivent être placés
sous `videos/{projectId}/`. Une ligne D1 stocke un chemin relatif (par exemple
`{videoId}/outputs/hls/renditions/{renditionId}/segments/`) et le worker refuse
tout chemin qui sort de ce préfixe projet.

| Artefact | Chemin relatif |
|---|---|
| Manifeste maître | `{videoId}/outputs/{output}/master.m3u8` ou `.mpd` |
| Playlist de flux | `{videoId}/outputs/{output}/renditions/{renditionId}/streams/{streamId}/playlist.m3u8` |
| Segment de rendition | `path` + `fileName` de `platform_video_rendition_segments` |
| Manifeste caption HLS | `{videoId}/outputs/{output}/captions/{captionId}/manifest` |
| Segment de caption | `path` + `fileName` de `platform_video_caption_segments` |
| VTT direct (DASH/CMAF) | `path` de `platform_video_captions` |
| Miniature | `path` de `platform_video_timelines` (`name != timeline.vtt`) |
| Timeline | `path` de la ligne `name = timeline.vtt` |

Les manifestes importés sont servis tels quels. À défaut, les manifestes HLS et
DASH sont reconstruits depuis les métadonnées de renditions `ready` et les
segments D1, comme la référence. Les types de contenu sont
`application/x-mpegurl`, `application/dash+xml`, `video/mp2t`,
`video/iso.segment`, `text/vtt` et le type image de la miniature.

Les octets servis depuis R2 gèrent un `Range` unique (`bytes=`, suffixe
`bytes=-N`, borne finale au-delà de la taille). Une plage insatisfiable répond
`416 storage_invalid_range` avec `Content-Range: bytes */size`. Les segments
sont `Cache-Control: private, max-age=31536000, immutable`; les captions
text/vtt portent un `ETag` et répondent `304` à `If-None-Match`.

## Isolation, ACL et limites

- Chaque requête est filtrée par `project_id`; les clés d'un autre projet
  reçoivent `404`.
- Le ACL du document vidéo est évalué pour les sessions et les invités
  (`read(...)`, `update(...)`, `delete(...)`, `write(...)`). Les clés API
  contournent le ACL comme dans la référence.
- La création vérifie le bucket (`enabled`), le fichier (`ready`), son MIME,
  sa taille (`maximumFileSize`) et l'accès au fichier (`fileSecurity`).
- Limites de débit par heure : 10 vidéos par projet, 15 renditions par vidéo,
  30 captions par vidéo, avec en-têtes `X-RateLimit-*`.
- La suppression d'une vidéo cascade les renditions, captions, segments et
  timelines en D1. Les objets R2 importés ne sont pas supprimés
  automatiquement (voir limites).

## Preuve

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-videos-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-videos-state

cd ../../..
node crates/fullboard/migration/fixtures/videos-api-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-videos-state/v3
```

La preuve couvre : CRUD vidéo, pagination/cursors, isolation projet, scopes,
validation du fichier/MIME/taille, cycle rendition pending → ready importée,
manifestes HLS/DASH importés, playlist générée, segments et `Range`,
cycle caption (défaut, langue, import, ETag, segment, manifeste HLS),
timeline/miniature, conflits `409`, suppression et cascade.

Sortie attendue :

```json
{"suite":"videos-api-proof","scope":"candidate","status":"passed","scenarios":[...]}
```

Exécution locale de référence (bundle dev `--dev --no-opt`, mêmes routes et
mêmes octets) : 26 scénarios `passed`, dont CRUD, pagination/cursors, filtres,
isolation projet, scopes, validation du fichier, cycle rendition, manifestes
importés HLS/DASH, playlist générée, `Range`/`416`, captions, timeline,
miniature, conflits `409` et cascade de suppression.

## Limites restantes

- Aucun encodage/timeline réelle : les créations restent `pending`, et les
  routes de lecture d'une rendition/caption non `ready` répondent `404`.
- Le redimensionnement/conversion de miniature n'est pas porté. Sans
  `width`/`height` et avec le format stocké, la miniature importée est servie;
  une transformation explicite répond `501 general_service_unsupported`.
- Les objets R2 importés ne sont pas nettoyés lors d'une suppression (les
  lignes D1 le sont). Un balayage des artefacts vidéo orphelins reste à faire.
- Les profils vidéo n'ont pas d'API dans ce module; ils sont lus depuis
  `platform_video_profiles`, la table de la surface project video profiles
  (migration `0111_project_platform.sql`), et validés à la création d'une
  rendition.
- Les playlists générées lisent au plus 5000 segments; une présentation plus
  longue doit être servie depuis un manifeste importé.
- L'énumération complète des méthodes de requête Utopia n'est pas portée :
  `containsAny`/`containsAll`, `regex`, `orderRandom` et les jointures
  répondent `501 general_query_unsupported`.