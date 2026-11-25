# Media import: avatar photos and video artifacts

**Status: design only, 2026-11-24.** This document specifies the two missing object
modes — `avatars-objects` and `videos-objects` — that complete the data-import
gap tracked as **B2** in [`final-gaps.md`](final-gaps.md). It does not implement
them, does not change `crates/fullboard/migration/src/main.rs`, and does not
touch code, config, migrations, the RFC or any other document.

Line references are from this working tree. The migration crate is under active
edit (`services.rs` is modified), so function names are the stable reference;
line numbers may drift by a few lines.

The earlier [`data-import.md`](data-import.md) §6.3 and §8 predate the SQL
halves: `avatars-sql` and `videos-sql` **already exist and are registered**
(`main.rs:1364`, `:1390`, `:1399`; `services.rs:write_videos_sql`,
`services.rs:write_avatars_sql`). What remains missing is the byte-import half.
`avatars-objects` and `videos-objects` have no dispatch arm today. §6.3's
"the whitelist drops `photoId`" is stale too: `users-sql` now copies
`photoId`/`photoSize` into `account_profile` but still does not write
`platform_user_photos`; see §2.1.

## Headline counts

| Metric | Count |
|---|---:|
| Metadata tables in scope | **10** |
| …tables that carry source rows | 9 |
| …allocator tables (must not be imported as data) | 1 |
| R2 object families in scope | **9** |
| …written by the two new commands | 7 |
| …already delegated to `storage-objects` | 1 |
| …optional, derived, not row-addressed | 1 |
| Existing SQL importers in scope | 2 (`avatars-sql`, `videos-sql`) |
| Missing object commands | **2** (`avatars-objects`, `videos-objects`) |

The failure mode today is silent in both directions:

* An imported user or team has no row in `platform_user_photos` /
  `platform_team_photos`, so `GET /v1/avatars/photo` falls through the provider
  chain to initials (`avatars/photo.rs:826`, `custom()` returns `None` when the
  object is absent). No error is logged and the exported photo is unrecoverable
  from the public API because the public model does not expose it.
* An imported video row points at a source file and child rows point at paths,
  but the bytes are absent. Playback returns 404 only when the user presses
  play; the console still lists the video as ready.

## 1. Scope and vocabulary

**Avatar objects** are the bytes behind `platform_user_photos.photo_id` and
`platform_team_photos.photo_id`. The reference stores them on the files device
under `_photos/{userId}/{photoId}` and `_photos_teams/{teamId}/{photoId}`
(`app/init/constants.php:157-158`). This port stores them in the `AVATARS` R2
bucket when bound, otherwise `FILES`, under a project-namespaced key
(`avatars/photo.rs:535`).

**Video artifacts** are every byte a video needs besides its source file:
rendition segments, generated caption VTTs, caption segments, timeline tile
sheets ("thumbnails", "sprites") and the timeline cue VTT. The source file is an
ordinary storage file and is already imported by `storage-objects`; it is not a
new object family.

**Not in scope**: generated flag/QR/credit-card/browser avatars
(`avatars/generated.rs`), storage-file previews, S3 object copies, function/site
build artifacts. Those have their own paths and their own import coverage.

### 1.1 Count reconciliation

Tables:

| Domain | Tables | Source-row tables imported by SQL | Allocator |
|---|---:|---:|---:|
| Avatars (`0105`) | 2 | 2 | 0 |
| Videos (`0107` + `0111`) | 8 | 7 | 1 (`platform_video_sequences`) |
| **Total** | **10** | **9** | **1** |

Object families:

| Domain | Families | Written by the new commands | Delegated to `storage-objects` | Optional / derived |
|---|---:|---:|---:|---:|
| Avatars | 2 | 2 | 0 | 0 |
| Videos | 7 | 5 | 1 (source) | 1 (masters/playlists) |
| **Total** | **9** | **7** | **1** | **1** |

Required objects at cutover:

```
avatars  = count(platform_user_photos) + count(platform_team_photos)
video    = count(rendition segments)
         + count(captions with status='ready' and path<>'')
         + count(caption segments)
         + count(timelines with path<>'')
sources  = count(platform_videos with a ready storage file)   # storage-objects
optional = packaged masters/playlists                         # not required
```

Commands that exist today and were read for this plan: `avatars-sql`,
`videos-sql`, `storage-objects`, `storage-sql`, `site-assets`,
`site-assets-local`, `worker-bundle`, `worker-bundle-local`, `compute-archive`,
`compute-archive-local`. Commands specified here and **absent from the
dispatch**: `avatars-objects`, `videos-objects`. No `*-local` twin is claimed
for either.

## 2. Metadata inventory

### 2.1 Avatars — 2 tables

Both tables were created by `0105_avatar_photos.sql`. Neither has a `response`
JSON column, a sequence, or an encryption field; they are pure owner-keyed
metadata.

| Table | Columns (all `NOT NULL`) | PK / FK | Notes |
|---|---|---|---|
| `platform_user_photos` | `project_id`, `user_id`, `photo_id`, `mime_type`, `size`, `updated_at` | PK `(project_id,user_id)`; FK `(project_id,user_id)` → `platform_users` `ON DELETE CASCADE`; `CHECK (size >= 0)` | One current photo per user. `photo_id` is generated per upload by the reference `Id::unique()`; the port's `identifiers::unique()` is 20 lowercase hex. Treat the value as opaque and validate it with the port's ID rule; warn, do not fail, if it does not have the port's 20-hex shape. |
| `platform_team_photos` | same shape with `team_id` | PK `(project_id,team_id)`; FK → `platform_teams` cascade | Same semantics for teams; kept separate because a team and a user can share an ID. |

Writer and reader:

* Live write path: `avatars/photo.rs:424` `replace()` inserts/upserts the row and
  `PUT`s the object; `:535` selects `AVATARS` then `FILES`.
* Key construction: `Owner::key()` at `:406` calls
  `keys::object(project, "avatars", ["users", user, photo])` or
  `["teams", team, photo]` (`storage/keys.rs:18`), yielding
  `{project}/avatars/users/{userId}/{photoId}` and
  `{project}/avatars/teams/{teamId}/{photoId}`.
* Read path: `custom()` at `:826` tries the namespaced key first, then the legacy
  unprefixed key (`_photos/{userId}/{photoId}`, `_photos_teams/{teamId}/{photoId}`,
  `:415`). The importer must write only the namespaced key; the proof asserts the
  legacy key is absent (`fixtures/avatars-proof.mjs:618-620`).
* Size and type: the live route caps photos at 5 MiB and accepts PNG/JPEG/WebP by
  magic bytes (`photo.rs:48`, `:341-362`, `:379-391`). D1 only enforces
  `size >= 0`, so the importer must enforce the 5 MiB cap and the magic-byte
  check itself.
* `users-sql` does preserve `photoId`/`photoSize` inside `account_profile`
  (`users.rs:658-689`), but it never writes `platform_user_photos`.
  `teams-sql` does not preserve any photo field (`teams.rs:88`). Therefore the
  photo side tables are written **only** by `avatars-sql`; do not use the user
  profile as an avatar source of truth. Note that copying those fields into
  `account_profile` also makes them visible in the imported account model, which
  the live port otherwise hides; that is a separate defect, not an import path.

`avatars-sql` input is one line per owner:

```json
{"kind":"user","projectId":"p","photo":{"ownerId":"u","photoId":"ph","mimeType":"image/png","size":2048,"path":"_photos/u/ph","updatedAt":"2026-04-01T00:00:00.000+00:00"}}
```

It validates IDs, MIME shape, `0 <= size <= 5 MiB`, and `updatedAt`, then upserts
the photo table (`services.rs:write_avatars_sql`). It does **not** open the blob,
does not detect the MIME from bytes, and allows `size = 0` (the live route does
not). Those are the exact gaps `avatars-objects` closes.

### 2.2 Videos — 8 tables

Seven tables come from `0107_videos.sql`; `platform_video_profiles` comes from
`0111_project_platform.sql:48`. Every table is project-FKed; renditions,
segments, captions and timelines cascade from their parents. Most rows keep the
reference model in `response` (JSON object); `platform_video_profiles` and
`platform_video_sequences` are the exceptions.

| Table | Row role | PK / unique / FK | Byte-bearing fields | Importable? |
|---|---|---|---|---|
| `platform_video_sequences` | Per-project allocator for `video`, `rendition`, `caption`, `timeline` sequences | PK `(project_id,kind)` | — | **No.** Never import rows. `videos-sql` seeds `last_sequence = max(imported sequence)` (`services.rs:1327-1336`). Writing it directly would desynchronize the allocator. |
| `platform_videos` | One row per video; source is a storage file | PK `(project_id,id)`; `UNIQUE (project_id,sequence)`; FK project | `bucket_id`, `file_id`, `size` (source size), `duration`; no object path | Yes; source bytes come from `storage-objects`/`storage-sql`. |
| `platform_video_profiles` | Encoding profile | PK `(project_id,id)`; `UNIQUE (project_id,width,height,video_bit_rate,audio_bit_rate,codec)`; FK project | — | Yes (metadata only). Duplicate tuples in the export fail at D1, not in the generator. |
| `platform_video_renditions` | One output rendition of a video | PK `(project_id,id)`; `UNIQUE (project_id,video_id,output,profile_id)`; FK `(project_id,video_id)` cascade | `size` (aggregate bytes); `metadata` JSON holds the HLS stream list / DASH MPD used for synthesized manifests. **No `path` column** — the reference rendition `path` and `error` are dropped by the port. | Yes (metadata). Bytes are addressed through segment rows, not through the rendition row. |
| `platform_video_rendition_segments` | Init and media segments of a rendition | PK `(project_id,id)`; FK `(project_id,rendition_id)` cascade; index `(project_id,rendition_id,stream_id,sequence)` | `path` (directory) + `file_name`; `stream_id`; `is_init`; no size column | Yes; needs `videos-objects`. |
| `platform_video_captions` | One caption track | PK `(project_id,id)`; FK `(project_id,video_id)` cascade | `path` (full file), `file_object_key` (source storage object), `size`, `status` | Yes; generated VTT needs `videos-objects`; a source file needs `storage-objects`. |
| `platform_video_caption_segments` | Segments of a caption | PK `(project_id,id)`; FK `(project_id,caption_id)` cascade | `path` (directory) + `file_name`; no size column | Yes; needs `videos-objects`. |
| `platform_video_timelines` | Thumbnail tile sheets and the cue VTT | PK `(project_id,id)`; `UNIQUE (project_id,video_id,name)`; FK `(project_id,video_id)` cascade | `path` (full file), `size`, `name` | Yes; needs `videos-objects`. |

Status enums enforced by D1 and by `videos-sql`:

* video `timeline_status`: `pending`, `started`, `ready`, `skipped`, `error`
* rendition `status`: `pending`, `started`, `ended`, `ready`, `error`, `aborted`
* caption `status`: `pending`, `started`, `ready`, `error`, `aborted`
* rendition `output`: `hls`, `dash`, `cmaf`

Import side effects:

`platform_videos` has three `AFTER INSERT/UPDATE/DELETE` triggers,
`platform_video_renditions` two, `platform_video_captions` three — eight outbox
triggers in total (`0107_videos.sql:172-238`). `videos-sql` neutralizes them per
row by deleting the exact `platform_webhook_deliveries` candidates and
`platform_outbox` rows it just created (`services.rs:suppress_video_outbox`,
`:1348`). This is why `videos-sql` must be applied as one batch and why
`webhooks-sql` remains the **last** data phase: an imported webhook must not
exist while earlier phases emit historical events.

`videos-sql` also enforces duplicate identities and duplicate `(project,kind)`
sequences while generating SQL (`VideosImport`, `services.rs:785`), carries
`$sequence` and timestamps, validates enums before emitting, sorts output
deterministically, and writes the seven content tables in FK-safe order:
profiles → videos → renditions → rendition segments → captions → caption
segments → timelines → sequence high-water. Re-running it is idempotent, proven
by `fixtures/services-proof.mjs:391-398`.

## 3. R2 object inventory

### 3.1 Object families

Nine families, of which eight are required for a faithful import and one is an
optional served-as-stored optimization.

| # | Family | Binding / bucket | Object key | Row that addresses it | HTTP content type | Imported by |
|---|---|---|---|---|---|---|
| 1 | User profile photo | `AVATARS` (fallback `FILES`) | `{project}/avatars/users/{userId}/{photoId}` | `platform_user_photos` `(project_id,user_id)` | `image/png` ∥ `image/jpeg` ∥ `image/webp`, detected from bytes | **`avatars-objects`** (new) |
| 2 | Team profile photo | `AVATARS` (fallback `FILES`) | `{project}/avatars/teams/{teamId}/{photoId}` | `platform_team_photos` `(project_id,team_id)` | same | **`avatars-objects`** (new) |
| 3 | Video source file | `FILES` | `platform_storage_files.object_key`, content-addressed `fullboard/imports/{sha256(...)}` | `platform_videos.bucket_id` + `file_id` (via `platform_storage_files`) | the file's MIME (video/*) | `storage-objects` + `storage-sql` (existing) |
| 4 | Rendition segments (init + media, every stream) | `FILES` | `videos/{project}/{segment.path}/{segment.file_name}` | `platform_video_rendition_segments` | `video/mp2t` (HLS) or `video/iso.segment` (DASH/CMAF); `video/mp4` accepted for an init segment | **`videos-objects`** (new) |
| 5 | Caption VTT (full track) | `FILES` | `videos/{project}/{caption.path}` | `platform_video_captions.path` | `text/vtt` | **`videos-objects`** (new) |
| 6 | Caption segments | `FILES` | `videos/{project}/{segment.path}/{segment.file_name}` | `platform_video_caption_segments` | `text/vtt` | **`videos-objects`** (new) |
| 7 | Timeline tile sheets ("thumbnails", "sprites") | `FILES` | `videos/{project}/{timeline.path}` where `name <> 'timeline.vtt'` | `platform_video_timelines` | `image/jpeg` (the reference writes JPEG sheets); PNG/WebP are served by extension if present | **`videos-objects`** (new) |
| 8 | Timeline cue VTT | `FILES` | `videos/{project}/{timeline.path}` where `name = 'timeline.vtt'` | `platform_video_timelines` | `text/vtt` | **`videos-objects`** (new) |
| 9 | Packaged masters / stream playlists | `FILES` | canonical only: `{videoId}/outputs/{output}/master.m3u8` (or `.mpd`) or `{videoId}/outputs/{output}/renditions/{renditionId}/streams/{streamId}/playlist.m3u8` | no row column | `application/x-mpegurl` / `application/dash+xml` | **optional**, `videos-objects` family `manifest` |

Notes that prevent inventing tables or keys:

* **There is no rendition object.** `platform_video_renditions` has no `path`
  column, and `videos-sql` discards the reference `videosRenditions.path`. The
  only addressable rendition bytes are the segment rows. A reference export that
  contains a rendition `path` but no `videosRenditionsSegments` rows cannot be
  imported: the path has nowhere to live and the bytes have no row to resolve
  them.
* **There is no sprite table.** "Sprites" and "thumbnails" are both
  `platform_video_timelines` rows whose `name` is an image filename. The VTT cue
  rewriter recognizes `previews/` and `sprites/` prefixes
  (`videos/playback.rs:158`), but both resolve to the thumbnail route and the
  same family. The reference generates a 4×4 JPEG tile sheet per group
  (`Videos/Workers/Videos.php:408-442`).
* **There is no separate source object family.** `platform_videos` stores
  `bucket_id`/`file_id`; the bytes live in the storage file imported by
  `storage-objects` (`storage.rs:100`). `videos-objects` must not duplicate
  them.
* **Path forms accepted by the worker.** `artifact_key()`
  (`videos/storage.rs:137`) accepts either `videos/{project}/{tail}` (already
  namespaced; the proof fixtures use this form, `videos-api-proof.mjs:177-178`)
  or a relative `{tail}` and prefixes `videos/{project}/`. It rejects a
  `videos/` prefix that names another project. The importer must enforce the
  same two forms and reject `/storage/videos/...`, device URIs, `..`, control
  characters, empty segments and keys over 1024 bytes (R2's limit; D1 allows
  2048-byte paths). The reference records `$deviceForVideos->getPath(...)`,
  which is host-dependent; the exporter must strip the device root before the
  row reaches `videos-sql`.
* **Master manifests are optional and derived.** `playback.rs:301` first tries
  the canonical key `{videoId}/outputs/{output}/master.{m3u8|mpd}` and, when it
  is absent, synthesizes the master from `rendition.metadata` plus segment rows.
  The per-stream playlist route (`:605`) and caption manifest route (`:783`)
  likewise fall back to generating a playlist from segment rows. Importing the
  reference packaged files is therefore an optimization, not a requirement; if
  imported, they must be placed at the canonical keys above or they will never
  be served.
* **Thumbnail resizing is 501.** `playback.rs:239-249` serves only the stored
  format; the import cannot satisfy `?width=`/`?output=` requests. Import the
  reference's stored JPEG sheets as-is.
* **Timeline needs at least one image row.** `playback.rs:99-112` returns 404
  when the video has no `platform_video_timelines` row with
  `name <> 'timeline.vtt'`, even if `timeline.vtt` exists.

### 3.2 Encryption and custom metadata

| Object family | Encryption at rest | R2 custom metadata | Imported representation |
|---|---|---|---|
| Avatar photos | none | none | plaintext bytes + `httpMetadata.contentType` only |
| Video artifacts (segments, captions, timelines, masters) | none | none | plaintext bytes + content type; the route supplies the served content type |
| Video source storage file | optional, `aes-256-gcm-segmented` (`storage/files/encryption.rs:4-20`) with `open-ssl-cipher`, `open-ssl-key`, `open-ssl-version` in custom metadata | envelope only | **plaintext only.** Objects without the envelope are explicitly served as plaintext (`encryption.rs:19-21`). `storage-objects` verifies the plaintext size and historical signature (`storage.rs:176-194`) and uploads plaintext. |
| Any reference custom metadata | not exported by the reference API | no destination in D1 or the port's object model | dropped; only HTTP content type is written |

Consequences:

1. Do not copy `open-ssl-*` metadata into an imported object. The port would
   then try to decrypt plaintext and fail closed. If a source export contains
   only ciphertext, it is **not importable** without the reference instance key
   and an out-of-band decrypt/verify step; that key must never appear in a
   manifest, JSONL or bundle.
2. Importing into a bucket whose policy says `encryption = true` still writes
   plaintext for imported objects; that is the existing `storage-objects`
   behavior and is why readers treat the absence of the envelope as plaintext.
   Record it as an audit exception, not a bug.
3. There is no user-defined metadata on avatars or video artifacts. A manifest
   that tries to carry `customMetadata`, cache-control or content-disposition
   should be rejected rather than silently dropped.

## 4. Existing import patterns this specification must match

Four patterns were read end to end. They are not interchangeable; the new
commands borrow specific parts of each.

### 4.1 `storage-objects` — stream in, manifest out

`crates/fullboard/migration/src/storage.rs:100` `write_objects()` shares one
parser with `storage-sql` (`:96`). For each `file` record it:

1. validates project/file/bucket IDs, sizes, MIME shape and upload completion
   (`chunksTotal == chunksUploaded`);
2. opens the local blob named by `blob`, checks it is a regular file with
   `sizeOriginal` bytes, and computes SHA-256, MD5 and multipart MD5 while
   reading (`verify_blob`, `:344-385`);
3. requires the historical `signature` and, when it is an MD5 or
   `md5-count`, compares it with the plaintext digests; a mismatch is fatal
   (`:178-194`);
4. derives a content-addressed key
   `fullboard/imports/{sha256(project,bucket,fileId,sha256)}` (`:196-197`);
5. emits `{"object_key","path","sha256","size","mime_type"}` as one JSON line
   (`Object`, `:42-49`), no SQL.

`storage-sql` independently derives the same key and writes
`platform_storage_files.object_key = 'fullboard/imports/...'`, `state='ready'`.
The pair is applied **objects first, rows second**. There is no bundle, no
read-back and no local uploader in this mode; the operator uploads the manifest.

### 4.2 `site-assets` / `site-assets-local` — content-addressed bundle

`site_assets.rs:46` prepares an output directory that must not already exist,
stages under a temporary sibling, then renames atomically. It writes:

* `objects/` — one file per SHA-256, so duplicate content is stored once;
* `objects.jsonl` — `{object_key,sha256,size,mime_type}` for every non-directory
  entry;
* `stage.sql` — one `INSERT ... ON CONFLICT DO UPDATE` per asset; a divergent
  `(directory,sha256,size,modified_at,content_type)` tuple sets `sha256 = NULL`,
  which violates the `NOT NULL`/length check and aborts the transaction instead
  of silently overwriting a different asset;
* `publish.sql` — one publication row;
* `bundle.json` — SHA-256 of `objects.jsonl`, `stage.sql`, `publish.sql`
  (`bundle_hashes`, `:322-330`).

`load_local` (`:264`) rechecks the bundle hashes, validates every manifest key
(`site-deployments/`, component rules, 64-hex digest), re-verifies every blob
against its manifest digest, then for each object runs
`wrangler r2 object put <bucket>/<key> --file ... --content-type ...`,
immediately `get`s it back to a temporary file, re-verifies the digest, and only
then executes `stage.sql` and `publish.sql` through `LocalWrangler`
(`local_wrangler.rs`, `--local --persist-to <state>`).

### 4.3 `compute-archive` / `compute-archive-local` — chunked manifest

`compute_archives.rs:135` takes explicit owner IDs and sequences, slices the
input into 5 MiB parts (`:17-18`, max 10 000 parts), writes `archive.json`
(owner, kind, filename, total size, whole-file SHA-256, per-part size/digest)
and `publish.sql`, then renames. `load_local` (`:192`) re-validates the manifest,
recomputes the whole-file digest from the parts, uploads each part under
`compute-archive/{scope}/{number}`, downloads and re-verifies each part, then
applies the SQL. The SQL uses a subselect against
`platform_compute_deployments` to resolve the deployment, and divergent content
sets `sha256 = NULL` to force a constraint failure (`:113-116`).

### 4.4 `worker-bundle` / `worker-bundle-local` — one validated object

`compute_bundles.rs:73` reads one `worker.json`, computes its digest, derives a
key through `worker_bundle::object_key()`, validates `Bundle::parse()` and the
byte length/digest/key relation, writes `bundle.json` + `publish.sql`, and
renames. `load_local` (`:105`) re-validates, uploads, downloads, re-parses,
then applies the SQL.

### 4.5 The bar for the two new commands

Extracted rules, all of which the media commands must satisfy:

1. **Staging**: output directory must not exist; write to a temporary sibling and
   rename only on success. Never write into the source tree.
2. **Determinism**: sort objects and rows; no timestamps, random values or
   machine-specific paths in the bundle. Two runs over the same input must be
   byte-identical.
3. **Strict input**: serde with `deny_unknown_fields`, identifiers validated,
   duplicate identities rejected, 1-based line numbers in every error, blank
   lines skipped.
4. **Digest before upload**: the generator reads every blob once, records exact
   size and SHA-256, and fails on a short read or a size disagreement.
5. **Digest after upload**: the applier reads the object back and re-hashes it;
   a `PUT` that returned success is not proof.
6. **Objects before rows**: a row that resolves to a missing object is a silent
   runtime gap (avatar initials, video 404). Never publish rows first.
7. **No transaction wrapper**: existing importers emit plain SQL; applying one
   file in one `d1 execute --file` batch is atomic only if the caller keeps it
   whole. Media SQL must be split per project and applied as one batch per
   project.
8. **Divergence must fail loudly**: the old content-addressed modes force a
   `NOT NULL` violation. Media keys are identity-addressed, so divergence
   detection moves into the applier (§5.5).
9. **No secrets in manifests**: no envelope keys, token secrets, signing keys,
   presigned URLs or credentials.

Deviations the media commands need:

* **Identity-addressed keys.** The avatar route resolves by `photoId`, and
  video rows resolve by path; the key cannot be a content hash. Idempotence
  therefore cannot rely on "same content ⇒ same key".
* **Image magic validation.** The migration crate has no image decoder
  (`crates/fullboard/migration/Cargo.toml`). `avatars-objects` can validate the
  PNG/JPEG/WebP signature, declared size and MIME, but full decode is a runtime
  HTTP check (§7.4).
* **Row-aware coverage.** The new commands must read the same rows as the SQL
  importers, not just a bag of blobs, so they can prove that every ready row has
  bytes and every byte has a row.

## 5. Command specification

Both commands are **prepare-only manifest emitters**, like `storage-objects`.
They do not talk to R2 and do not emit SQL. The existing `*-local` twins show
how an applier is built; adding `avatars-objects-local` /
`videos-objects-local` is a separate task (§9), not part of this contract.

### 5.1 Common contract

```
fullboard-migration avatars-objects <avatars-jsonl> <blob-root> <output-dir>
fullboard-migration videos-objects  <videos-jsonl> <artifacts-jsonl> <blob-root> <output-dir>
```

* Exactly these positional arguments; no flags. A wrong count prints the usage
  line and exits 1, matching the crate's `main() -> Result<()>` behavior and the
  existing `site-assets` / `compute-archive` modes.
* `<blob-root>` is a directory. Every blob path in the input is relative to it;
  absolute paths, `..`, empty components and control characters are rejected.
  This is stricter than `storage-objects` (which opens an arbitrary `blob` path)
  because media manifests are generated by an external export step.
* `<output-dir>` must not exist. Stage in a temporary sibling and rename.
* stdout is reserved; human output goes to stderr.
* Exit codes: `0` success, `1` on any error (malformed input, invalid CLI, or a
  required object missing/rejected). The reason is in stderr, not the exit code.
* Input is UTF-8 JSONL, one object per line, blank lines skipped, errors name
  the 1-based record number and the field.

Output bundle:

```
<output-dir>/
  objects.jsonl     # one line per object, sorted by object_key
  coverage.json     # deterministic counts, missing/extra lists, warnings
  bundle.json       # hashes of the two files above + totals
  rejected.jsonl    # one line per rejected input/artifact, empty when clean
```

`bundle.json` is written only on exit 0. On exit 1 the other three files are
still written for diagnosis.

### 5.2 `avatars-objects`

Input is the exact file passed to `avatars-sql` — one line per owner, with the
same `kind`/`projectId`/`photo` (or `user`/`team`) shapes
(`fixtures/services-avatars.jsonl`). One stream, two commands:

```
fullboard-migration avatars-sql      < services-avatars.jsonl
fullboard-migration avatars-objects  services-avatars.jsonl exports/blobs out/avatars
```

Validation per line, in order:

1. `projectId` non-empty, no NUL; `kind` ∈ `user|team`; `ownerId`/`photoId` pass
   the port's ID rule (`valid_id`: ≤36 bytes, starts alphanumeric,
   `[A-Za-z0-9._-]`); duplicate `(kind,project,owner)` is fatal. Duplicate
   `(project,owner,photo)` is also fatal: two owners may share a photo ID, but
   one owner cannot name the same photo twice in the file.
2. `mimeType` is one of `image/png`, `image/jpeg`, `image/webp`.
3. `size` is an integer in `1..=5*1024*1024`. Zero is rejected even though
   `avatars-sql` accepts it: a zero-byte object can never decode, so the row
   would be a permanent silent fallback.
4. `updatedAt` is RFC-3339 (`avatars-sql` already requires it); it is copied to
   the manifest as `row_updated_at` for the overwrite check.
5. `photo.path` is a relative blob path. Resolve it under `<blob-root>`; require
   a regular file; `metadata.len() == size`.
6. Read the file once: compute SHA-256; detect the image type from magic bytes
   (`\x89PNG\r\n\x1a\n`, `\xFF\xD8\xFF`, `RIFF....WEBP`); require the detected
   type to equal `mimeType`. A mismatch is a rejection, not a rewrite: the D1
   row and the bytes must agree.
7. Derive the key:
   `{project}/avatars/users/{userId}/{photoId}` or
   `{project}/avatars/teams/{teamId}/{photoId}`. The key contains only validated
   IDs, so traversal is structurally impossible; still assert no segment is
   `.`, `..`, empty or >1024 bytes total.

Object line:

```json
{"object_key":"p/avatars/users/u/ph","path":"_photos/u/ph","sha256":"<64 lowercase hex>","size":2048,"mime_type":"image/png","bucket":"AVATARS","family":"avatarUser","project_id":"p","row_id":"u","owner_id":"u","photo_id":"ph","row_updated_at":"2026-04-01T00:00:00.000+00:00"}
```

`family` is `avatarUser` or `avatarTeam`. `bucket` is the preferred binding;
the applier falls back to `FILES` when `AVATARS` is not configured (the reader
already does, `photo.rs:535`).

Coverage rules:

* Every accepted line contributes exactly one object and one row.
* The count of `avatarUser` objects must equal the number of distinct user
  owners; the same for teams.
* Rejected lines never appear in `objects.jsonl`.
* There is no "extra object" concept: the input is the key set.

### 5.3 `videos-objects`

Input has two files:

* `<videos-jsonl>` — exactly the file passed to `videos-sql` (the same wrapper
  shapes: `video`, `profile`, `renditions[]`, `renditionSegments[]`,
  `captions[]`, `captionSegments[]`, `timelines[]`). The command parses it
  read-only and never emits SQL.
* `<artifacts-jsonl>` — one line per local blob, generated by the export step:

```json
{"projectId":"p","family":"renditionSegment","videoId":"v","rowId":"seg-1","blob":"videos/v/outputs/hls/renditions/r/segments/seg-1.ts","sha256":"<64 lowercase hex>","size":48213,"mimeType":"video/mp2t"}
```

Families and how the key is derived:

| `family` | Required identity | Key derivation | D1 size check |
|---|---|---|---|
| `renditionSegment` | `projectId`, `videoId`, `rowId` (segment ID), `blob` | `join(segment.path, segment.file_name)` under `videos/{project}/` | none (no size column); optional aggregate report |
| `caption` | `projectId`, `videoId`, `rowId` (caption ID), `blob` | `caption.path` is the full file | `size == captions.size` |
| `captionSegment` | `projectId`, `videoId`, `rowId` (caption segment ID), `blob` | `join(segment.path, segment.file_name)` | none |
| `timeline` | `projectId`, `videoId`, `rowId` (timeline ID), `blob` | `timeline.path` is the full file; `name` decides image vs VTT | `size == timelines.size` |
| `manifest` | `projectId`, `videoId`, `output`, `objectPath` | canonical `{videoId}/outputs/{output}/...` | none; optional |

`rowId` must resolve to a row in `<videos-jsonl>` for every family except
`manifest`; the command cross-checks `videoId` and, for segments, the parent
rendition/caption and its `videoId`. A non-manifest artifact line that resolves
to no row is a rejection, not an extra upload — this is how the command prevents
unbounded/off-project writes. A `manifest` line is validated against the video
and output enums instead.

Key derivation, applied to the row's path (not to the blob path):

```
tail = row_path.trim_start_matches('/')
if tail.starts_with("videos/"):
    require tail starts with "videos/{projectId}/"
    key = tail
else:
    key = "videos/{projectId}/" + tail
```

Then append `file_name` for segment families with exactly one `/` separator
(`videos/storage.rs:join_path` trims both sides). Validate the resulting key:
≤1024 bytes, no empty/`.`/`..`/control segments, no cross-project prefix.
Reject `/storage/videos/...` and any device URI before this step: the exporter
must have normalized those away.

Validation per artifact:

1. `blob` relative to `<blob-root>`; regular file; size in
   `1..=5*1024*1024*1024` (the R2 single-`PUT` ceiling; a 6-second segment is
   far below it). Reject a size mismatch with the optional `size` field.
2. Compute SHA-256; if `sha256` is supplied, it must match. Never trust a
   supplied digest without recomputing.
3. `mimeType` must be in the allowed set for the family: `video/mp2t`,
   `video/iso.segment`, `video/mp4` for rendition segments; `text/vtt` for
   caption/captionSegment/timeline VTT; `image/jpeg`, `image/png`, `image/webp`
   for timeline images; `application/x-mpegurl` / `application/dash+xml` for
   manifests. The route supplies the served type for video artifacts, so this is
   metadata hygiene rather than a playback requirement.
4. One key may appear only once across all families. Duplicate key with a
   different row is a hard error; duplicate key with the same row and digest is
   deduplicated with a warning.

Required-coverage rules (all fail the command):

* Every row in `platform_video_renditions` with `status = 'ready'` has at least
  one `renditionSegment` with `is_init = 0`, and every segment row for that
  rendition has an artifact. If `metadata.hls[].id` declares stream IDs, every
  declared stream with segments has at least one media segment. Init segments
  are required when any `is_init = 1` row exists.
* Every `platform_video_captions` row with `status = 'ready'` and non-empty
  `path` has a `caption` artifact whose size equals `captions.size`.
* Every `platform_video_captions` row with `status = 'ready'` and empty `path`
  has at least one `captionSegment` artifact, otherwise it has no servable body.
* Every `platform_video_caption_segments` row has a `captionSegment` artifact.
* Every `platform_video_timelines` row with non-empty `path` has a `timeline`
  artifact; `size` is exact. A video whose only timeline row is `timeline.vtt`
  is reported as a warning: the route still 404s without an image row. A video
  with image sheets but no `timeline.vtt` row is also a warning: the route then
  looks for the default `{videoId}/timeline/timeline.vtt`, which has no row to
  address it in this manifest; import that object manually or add the row.
* Every `platform_video_renditions` row with `status != 'ready'` is **not**
  required to have bytes (see §8); its segment rows, if any, still are, because
  a row without bytes can never be served.
* Source files are not checked here. The verification phase joins
  `platform_videos.bucket_id/file_id` to `platform_storage_files` (§7.3).

Non-goals: transcoding, thumbnail resize, caption extraction, master synthesis.
The command only moves bytes that already exist.

### 5.4 Manifest and bundle schemas

`objects.jsonl` line (common fields first, provenance after):

| Field | Type | Required | Meaning |
|---|---|---|---|
| `object_key` | string | yes | exact R2 key, already namespaced |
| `path` | string | yes | local blob path as supplied (relative to blob root) |
| `sha256` | 64-char lowercase hex | yes | digest of the exact bytes |
| `size` | integer | yes | exact byte length |
| `mime_type` | string | yes | stored HTTP content type |
| `bucket` | `"AVATARS"` ∥ `"FILES"` | yes | preferred binding; reader falls back as documented |
| `family` | enum (§5.2 for avatars, §5.3 for video) | yes | provenance |
| `project_id` | string | yes | tenant |
| `video_id` | string | video families | video parent |
| `row_id` | string | all except `manifest` | row that addresses the bytes |
| `owner_id` | string | avatars/segments | user/team, rendition or caption ID |
| `stream_id` | integer | rendition segments | stream the segment belongs to |
| `photo_id` | string | avatars | `photoId` from the row |
| `row_updated_at` | RFC-3339 | all except `manifest` | version used by the overwrite check: the row's own `updated_at` when it has one (`platform_user_photos`, `platform_video_renditions`, `platform_video_captions`), otherwise the parent video's `$updatedAt` (rendition segments, caption segments, timelines) |
| `row_revision` | integer | renditions/captions | `revision` when present |

`artifacts.jsonl` (input to `videos-objects`): `projectId`, `family`,
`videoId`, `rowId`, `blob`, optional `sha256`, `size`, `mimeType`, and for
`manifest` only `output` + `objectPath`.

`coverage.json` (deterministic, sorted keys, no generation timestamp):

```json
{
  "version": 1,
  "command": "videos-objects",
  "objects": 42,
  "bytes": 4839201,
  "families": {"renditionSegment": 30, "caption": 2, "captionSegment": 8, "timeline": 2},
  "rows": {"renditionsReady": 2, "captionsReady": 2, "timelines": 2},
  "missing": [],
  "extra": [],
  "rejected": 0,
  "warnings": []
}
```

`missing`/`extra` entries are `{"family","projectId","videoId","rowId"}` sorted
lexicographically. `rejected.jsonl` carries the original line plus a `reason`
and `record` number; it never carries a blob's contents.

`bundle.json`:

```json
{
  "objects.jsonl": "<sha256 of the file>",
  "coverage.json": "<sha256 of the file>",
  "objects": 42,
  "bytes": 4839201,
  "objects_digest": "<sha256 over sorted object lines, newline-joined>"
}
```

`objects_digest` is the stable identity of the set. It is what the applier and
the verification run compare; individual digests protect the bytes.

### 5.5 Checksums and idempotence

Digests:

* SHA-256 only. The earlier `data-import.md` claim that avatars are MD5-verified
  is wrong: the avatar route resolves by `photoId`, not by digest; MD5 in this
  codebase is the historical storage-file signature verified by
  `storage-objects`.
* Sizes are exact, not advisory. `captions.size` and `timelines.size` are
  checked against the blob; rendition segments have no size column, so the
  manifest size is the only record and `rendition.size` is reported as an
  aggregate diagnostic (playlists and init files may make the two differ).
* Bundle integrity: `bundle.json` hashes `objects.jsonl` and `coverage.json`;
  `objects_digest` locks the set.

Apply order and the overwrite rule:

1. For each object: `GET` the existing key to a temporary file (if any) and
   hash it.
2. Absent → `PUT`, then `GET` + hash again.
3. Present, same digest → skip (idempotent re-run).
4. Present, different digest:
   * **Avatars**: abort. `photo_id` is unique per upload, so the same key with
     different bytes is corruption. A newer photo uses a new `photo_id` and
     therefore a new key.
   * **Video artifacts**: compare `row_updated_at`/`row_revision` in the
     manifest with the D1 row:
     - bundle is newer (D1 timestamp older) → overwrite, then re-verify; the
       reference re-encodes timeline sheets under stable names, so this is
       legitimate.
     - equal timestamp/revision → abort; same row version with different bytes
       is corruption.
     - bundle is older (D1 timestamp newer) → abort; a stale bundle must never
       regress playback.
5. `PUT` only after the check; a plain `wrangler r2 object put` always
   overwrites, so the check must run immediately before it.

SQL idempotence, already true:

* `avatars-sql` upserts by `(project,owner)`; re-running converges.
* `videos-sql` upserts every table, seeds `platform_video_sequences` with
  `max(last_sequence, excluded)`, and re-deletes the exact outbox rows its
  inserts created. `fixtures/services-proof.mjs:391-398` proves a second run
  changes no table counts.
* Neither importer emits a transaction wrapper. Apply each project's file as one
  batch; a chunked apply can leave half a project imported.

Object lifecycle and convergence:

* Re-importing an avatar with a new `photoId` leaves the previous object behind.
  The live route deletes the previous key on upload (`photo.rs:512-518`); the
  importer does not. Query the previous keys from `platform_user_photos` /
  `platform_team_photos` before `avatars-sql`, then delete keys that are not in
  the new manifest after a verification window.
* Re-importing video timelines can leave old sheet names if the new export uses
  fewer/different names. Compute the orphan set as `old rows − new manifest`
  under `videos/{project}/`, report it, and delete only inside that prefix.
* Never delete keys from another project or from the `fullboard/imports/`
  storage namespace as part of a media cleanup.

### 5.6 Apply and FK order

```
0. wrangler d1 migrations apply                 # schema only
1. projects-sql → teams-sql → users-sql          # owners exist
2. storage-objects → storage-sql                 # video sources exist (also file tokens)
3. videos-objects → upload + verify → videos-sql # bytes first, rows second
4. avatars-objects → upload + verify → avatars-sql
5. … other phases per data-import.md …
6. webhooks-sql                                  # last
```

Why this order:

* `platform_user_photos` and `platform_team_photos` have real FKs to users and
  teams. `avatars-sql` before those rows fails with `FOREIGN KEY`. Bytes before
  rows means a published row always resolves.
* `platform_videos.bucket_id/file_id` are not FKs, but playback resolves them
  through `platform_storage_files` with `state='ready'`
  (`videos/storage.rs:92-99`). Import the source objects and rows first so the
  post-import check can prove linkage.
* Renditions/segments/captions/timelines have FKs to videos and parents.
  `videos-sql` already emits them parents-first; do not split a project across
  phases in a way that reorders them.
* `videos-sql` has eight outbox trigger definitions over the video, rendition and
  caption tables; its suppression is exact-match. Apply it as one batch and do
  not have imported webhooks live yet. `webhooks-sql` remains last for the same
  reason it is last in `data-import.md` §8.2.
* `platform_video_sequences` is seeded by `videos-sql`; never import it
  separately.

Console project first, then tenant projects, matching the rest of the campaign.

## 6. Reference export and source expectations

No media-byte exporter exists in this repository. The contract below is what an
external dump must satisfy; it is not a command that can be run today.

### 6.1 Quiescence

Export from a read-only reference instance:

* no avatar upload/delete during the dump (a new upload changes `photoId` and
  orphans the staged blob);
* no video ingest, rendition, caption or timeline job (the worker wipes and
  regenerates timeline rows, and writes segments while ffmpeg runs);
* no storage-file delete (the video source would disappear between the two
  passes).

If the reference cannot be frozen, take the collection dump first, then the
byte dump, then re-dump any row whose `$updatedAt` moved; do not mix a newer byte
tree with an older row set.

### 6.2 Collection dumps

| Port input | Reference collection | Required fields |
|---|---|---|
| `videos-sql` | `videos` | `$id`, `$sequence`, `$createdAt`, `$updatedAt`, `$permissions`, `bucketId`, `fileId`, `name`, `size`, `format`, `duration`, dimensions/codecs/bitrates, `timelineStatus` |
| | `videosProfiles` | `$id`, `$sequence`, `$createdAt`, `$updatedAt`, `name`, `codec`, `width`, `height`, `videoBitRate`, `audioBitRate` |
| | `videosRenditions` | `$id`, `$sequence`, `$videoId`, `profileId`, `output`, `codec`, `status`, `revision`, dimensions/bitrates, `metadata`, `targetDuration`, `size`, timestamps |
| | `videosRenditionsSegments` | `$id`, `$sequence`, `renditionId`, `streamId`, `isInit`, `fileName`, `path`, `duration` |
| | `videosCaptions` | `$id`, `$sequence`, `$videoId`, `bucketId`/`fileId` (source, optional), `fileObjectKey`, `name`, `code`, `default`, `status`, `revision`, `targetDuration`, `size`, `path` |
| | `videosCaptionsSegments` | `$id`, `$sequence`, `captionId`, `fileName`, `path`, `duration` |
| | `videosTimelines` | `$id`, `$sequence`, `$videoId`, `name`, `path`, `size` |
| `avatars-sql` / `avatars-objects` | `users`, `teams` | `$id`/`id`, `photoId`, `photoSize`, `$updatedAt`; the MIME is not on the user document, so the exporter must derive it from the blob and write `photoMimeType`, or emit the `{kind,projectId,photo:{...}}` wrapper directly |

Rules:

* Internal IDs (`videoInternalId`, `renditionInternalId`, `captionInternalId`,
  `profileInternalId`, `bucketInternalId`, `fileInternalId`) are not columns in
  the port. Keep the public IDs (`videoId`, `renditionId`, `captionId`,
  `profileId`, `bucketId`, `fileId`), which the reference documents already
  carry.
* Preserve `$sequence` and `$createdAt`/`$updatedAt`; never synthesize a
  sequence. `videos-sql` seeds the allocator from them.
* Carry `$permissions` into the video/caption/profile response document; the
  playback routes authorize against it (`videos/data.rs:video_or_not_found`).
* One JSONL line may carry a video plus its child arrays, or children alone
  under `{projectId, renditions: [...]}`; the importer's duplicate check spans
  lines and sorts deterministically.
* Every avatar line needs `photo.path` for the byte pass, pointing at the staged
  blob relative to `<blob-root>`. `avatars-sql` ignores it; `avatars-objects`
  requires it. The reference user/team documents do not carry that path, so the
  exporter must add it.

### 6.3 Byte dump layout

Stage the reference storage devices as a plain directory tree; every path in
the JSONL is relative to `<blob-root>`.

| Reference source | Staged path (relative to blob root) | Port D1 value / key |
|---|---|---|
| files device `_photos/{userId}/{photoId}` | `_photos/{userId}/{photoId}` | row only; key `{project}/avatars/users/{userId}/{photoId}` |
| files device `_photos_teams/{teamId}/{photoId}` | `_photos_teams/{teamId}/{photoId}` | row only; key `{project}/avatars/teams/{teamId}/{photoId}` |
| videos device `<videoId>/<rendition-name>-<renditionId>/...` | `videos/{videoId}/...` | D1 `path` must be normalized to `videos/{project}/{tail}` or `{tail}`; the key is `videos/{project}/{tail}` |
| videos device `<videoId>/captions/<captionId>.vtt` | `videos/{videoId}/captions/...` | `platform_video_captions.path` = full file path |
| videos device `<videoId>/timeline/<name>` | `videos/{videoId}/timeline/...` | `platform_video_timelines.path` = full file path |
| storage device object for the source | existing `storage-objects` export | `platform_storage_files.object_key` = `fullboard/imports/...` |

Normalization rules for the videos device:

* Strip the device root (`/storage/videos`, `storage/videos`, or the configured
  device URI) and any leading `/`.
* Keep the `<videoId>/...` tail exactly as written by the packager. Do **not**
  rewrite it into the canonical `outputs/{output}/renditions/...` layout: the
  port reads segment and timeline rows by path and synthesizes masters when the
  canonical file is absent.
* A path that still contains the host device root is rejected by
  `videos-objects`; a path that names another project is rejected by the
  worker's `artifact_key`.

### 6.4 What the reference must provide, and what it cannot

Must provide:

* `photoId` and `photoSize` from the raw user/team documents. The public
  `/v1/users` model does not expose them; an export built only from the public
  API loses the avatar before the importer runs.
* The actual blobs. A row with a `photoId` and no file is not importable.
* `videosRenditionsSegments` rows, not just rendition `path` values. The port
  has no rendition path column.
* `videosTimelines` rows and their files, including at least one image sheet for
  a playable timeline.
* Source file rows for every `bucketId`/`fileId`; otherwise the video has no
  source to play.

Cannot provide:

* The reference instance key or the `open-ssl-*` envelope for encrypted storage
  files. If the storage export only has ciphertext, it cannot be imported
  without an out-of-band decrypt step; the key must not be written into any
  media artifact.
* Reference custom metadata. Only the HTTP content type survives.
* A transcoder. The reference's ffmpeg output can be exported, but it cannot be
  regenerated in this port (no video encoder in `worker/src`; `final-gaps.md`
  B6).
* Signed-URL history. File tokens are port-signed; an imported storage row can
  get a new token, an old reference-signed URL will not verify.

## 7. Verification

### 7.1 Manifest arithmetic

```bash
# objects, total bytes, distinct digests
jq -s '{objects:length, bytes:(map(.size)|add), digests:(map(.sha256)|unique|length)}' \
  out/avatars/objects.jsonl

# every blob still matches its recorded digest
jq -r '[.sha256, .path] | @tsv' out/avatars/objects.jsonl |
  while IFS=$'\t' read -r digest path; do
    printf '%s  %s\n' "$digest" "$BLOB_ROOT/$path"
  done | sha256sum -c -
```

(`$BLOB_ROOT` is the staged `<blob-root>`; use the real path.) The bundle
must satisfy `objects == coverage.objects`, `bytes == coverage.bytes`, and
`bundle.json`'s two file hashes must match `sha256sum objects.jsonl
coverage.json`.

### 7.2 R2 round-trip

For every manifest line:

```bash
key="$BUCKET_NAME/$object_key"
tmp=$(mktemp)
wrangler r2 object get "$key" --file "$tmp" --config "$CONFIG" ${LOCAL_FLAGS}
digest=$(sha256sum "$tmp" | cut -d' ' -f1)
test "$digest" = "$sha256" || { echo "mismatch: $object_key"; exit 1; }
```

`LOCAL_FLAGS` is `--local --persist-to <state>` for a local Miniflare run, as
`LocalWrangler` does (`local_wrangler.rs`). Bucket names in the local config are
`fullboard-avatars-local` and `fullboard-files-local`
(`crates/fullboard/worker/wrangler.toml:40-58`); production uses the deployed
bucket names.

Counts must match: avatar objects = `platform_user_photos` +
`platform_team_photos` rows; video objects = the sum of the required families in
`coverage.json`. The appliers in this tree only use `wrangler r2 object get/put`;
absence and orphan checks therefore use the manifest key set and the old-row set
(§5.5), not a bucket scan.

### 7.3 D1 row linkage

Run after the SQL halves:

```sql
-- avatars: every photo row has a parent (FK should already guarantee 0)
SELECT count(*) AS orphans FROM platform_user_photos p
LEFT JOIN platform_users u ON u.project_id=p.project_id AND u.id=p.user_id
WHERE u.id IS NULL;
SELECT count(*) AS orphans FROM platform_team_photos p
LEFT JOIN platform_teams t ON t.project_id=p.project_id AND t.id=p.team_id
WHERE t.id IS NULL;

-- videos: every source resolves to a ready storage file
SELECT count(*) AS missing_sources FROM platform_videos v
LEFT JOIN platform_storage_files f
  ON f.project_id=v.project_id AND f.bucket_id=v.bucket_id AND f.id=v.file_id AND f.state='ready'
WHERE f.id IS NULL;

-- ready renditions with no media segment
SELECT r.project_id,r.video_id,r.id,count(s.id) AS segments
FROM platform_video_renditions r
LEFT JOIN platform_video_rendition_segments s
  ON s.project_id=r.project_id AND s.rendition_id=r.id
WHERE r.status='ready'
GROUP BY r.project_id,r.video_id,r.id HAVING count(s.id)=0;

-- ready captions with neither a full VTT nor segments
SELECT c.project_id,c.video_id,c.id
FROM platform_video_captions c
WHERE c.status='ready' AND c.path=''
  AND NOT EXISTS (SELECT 1 FROM platform_video_caption_segments s
                  WHERE s.project_id=c.project_id AND s.caption_id=c.id);

-- timeline rows that claim bytes but have size 0
SELECT project_id,video_id,id,name,path FROM platform_video_timelines
WHERE path<>'' AND size=0;
```

Every query must return 0 rows. Then compare the row set (`project_id` + the
table's primary id) with the manifest `row_id` set; a row that is in D1 but not
in the manifest is a missing object even if the SQL checks above pass (they only
check existence of rows, not bytes).

`rendition.size` vs the sum of its imported segment sizes is informational: the
reference counts every file ffmpeg wrote (including playlists/init) and the
manifest may omit optional packaged files. Report the delta; do not gate on
equality.

### 7.4 HTTP download and preview

**Storage source (signed token).** Create a file token with a `tokens.write`
API key, then redeem it:

```bash
POST /v1/tokens/buckets/{bucketId}/files/{fileId}
# → 201 {"secret":"<jwt>"}

GET /v1/storage/buckets/{bucketId}/files/{fileId}/download?token=<jwt>
GET /v1/storage/buckets/{bucketId}/files/{fileId}/preview?token=<jwt>
```

The download body hash must equal the storage manifest digest. `preview`
requires the bucket's `transformations` policy (otherwise 400/501); only run it
when enabled. This is the only "signed" path in this document — avatars and
video artifacts have no signed URLs.

**Avatar (authenticated route, not signed).** With a project session or an API
key holding `avatars.read`:

```bash
GET /v1/avatars/photo?userId={userId}&width=64&height=64
GET /v1/avatars/teams/{teamId}/photo?width=64&height=64
```

Acceptance:

* 200 with `image/png` (or the requested output).
* The body differs from the initials/placeholder body for the same `name` or
  team name. A cheap way to obtain the placeholder is to request a different,
  nonexistent owner with the same name; if the bytes are identical, the custom
  photo was not found and the import silently fell back.
* The D1 row's `photo_id`, `mime_type` and `size` equal the manifest line, and
  the object key equals the one in the manifest.

**Video playback.** With a project session/key authorized by the video's
`$permissions`:

```bash
GET /v1/videos/{videoId}/outputs/hls/master.m3u8
GET /v1/videos/{videoId}/outputs/hls/renditions/{renditionId}/streams/0/playlist.m3u8
GET /v1/videos/{videoId}/outputs/hls/renditions/{renditionId}/segments/{segmentId}
GET /v1/videos/{videoId}/outputs/hls/captions/{captionId}/manifest
GET /v1/videos/{videoId}/outputs/hls/captions/{captionId}/segments/{segmentId}
GET /v1/videos/{videoId}/timelines
GET /v1/videos/{videoId}/thumbnails/{thumbnailId}
```

Acceptance: status 200; body hash equals the manifest digest for stored
segments/captions/timelines/thumbnails; `Range: bytes=0-3` returns 206 with four
bytes; HLS master/playlist bodies start with `#EXTM3U` and carry
`?project={project}` on their URIs when synthesized; a DASH master is XML with an
`MPD` root; the timeline body is the
stored VTT at the `timeline.vtt` row path, or the object at the default
`{videoId}/timeline/timeline.vtt` when that row is absent (the route never
synthesizes a VTT, and it requires at least one image sheet first); a thumbnail
request for the `timeline.vtt` row returns 404; `?project={other}` returns 404.
A ready rendition with zero bytes must fail this section before cutover.

### 7.5 Event and ordering checks

```sql
-- imported videos must not have queued any outbox event
SELECT count(*) FROM platform_outbox
WHERE project_id=? AND (event LIKE 'videos.%' OR audit_resource LIKE 'video/%');

-- and no delivery candidates for those events
SELECT count(*) FROM platform_webhook_deliveries d
JOIN platform_outbox o ON o.id=d.outbox_id
WHERE d.project_id=? AND o.event LIKE 'videos.%';
```

Both must be 0 immediately after `videos-sql`. If they are not, the suppression
did not match (timestamps/events changed) or the file was applied in pieces.
Repeat the check after a second import to prove idempotence.

### 7.6 Evidence map

| Claim | Source |
|---|---|
| `avatars-sql` / `videos-sql` registered; object modes absent | `crates/fullboard/migration/src/main.rs:1364,1388-1399` |
| Avatar table shape and cascade | `crates/fullboard/worker/migrations/0105_avatar_photos.sql:13-27` |
| Avatar key, bucket fallback, read fallback | `crates/fullboard/worker/src/avatars/photo.rs:406-416,535,826-840` |
| No legacy key written | `crates/fullboard/migration/fixtures/avatars-proof.mjs:618-620` |
| Video table shapes, statuses, triggers | `crates/fullboard/worker/migrations/0107_videos.sql:12-170,172-238`; `0111_project_platform.sql:48-64` |
| Video importer order, validation, suppression, sequence seed | `crates/fullboard/migration/src/services.rs:write_videos_sql`, `:suppress_video_outbox`, `:1327-1336` |
| Avatar importer validation | `crates/fullboard/migration/src/services.rs:write_avatars_sql` |
| Key normalization and cross-project rejection | `crates/fullboard/worker/src/videos/storage.rs:137-147`; `storage/keys.rs:18-38` |
| Optional masters / synthesized playlists | `crates/fullboard/worker/src/videos/playback.rs:301,605,783`; `videos.rs:120-155` |
| Thumbnail resize 501 and timeline 404 | `crates/fullboard/worker/src/videos/playback.rs:99-112,239-249` |
| Imported storage files are plaintext; envelope fields | `crates/fullboard/worker/src/storage/files/encryption.rs:14-21,45,58-60` |
| `storage-objects` manifest, signature check, content-addressed key | `crates/fullboard/migration/src/storage.rs:100-234,344-385` |
| Site-asset bundle, conflict-to-NULL, put/get/verify | `crates/fullboard/migration/src/site_assets.rs:46-121,264-330` |
| Compute archive parts and SQL | `crates/fullboard/migration/src/compute_archives.rs:17-18,77-132,135-236` |
| Worker bundle manifest and SQL | `crates/fullboard/migration/src/compute_bundles.rs:20-137` |
| Local bucket names and bindings | `crates/fullboard/worker/wrangler.toml:40-58` |
| Re-import idempotence | `crates/fullboard/migration/fixtures/services-proof.mjs:391-398` |
| Object path convention in proofs | `crates/fullboard/migration/fixtures/videos-api-proof.mjs:177-178,340-395,544-566` |
| Reference video path roots and timeline sprite generation | `app/init/constants.php:151-158`; `src/Appwrite/Platform/Modules/Videos/Workers/Videos.php:408-442,928-940,1431-1450` |
| Reference avatar paths | `src/Appwrite/Platform/Modules/Avatars/Http/Photo/Base.php:34-35`; `.../Teams/Photo/Base.php:25-26` |

## 8. Objects that cannot be imported

Each row is a hard stop or an explicit warning; none is silently ignored.

| Item | Why it cannot be imported | Handling |
|---|---|---|
| Avatar row without `photoId` / `photoSize` / MIME | The public user/team model hides them; a dump built from the public API has no key and no size. | **Reject the line.** Do not write `platform_*_photos`; report it. The account keeps its initials. |
| Avatar bytes missing, zero-length, or not PNG/JPEG/WebP | No bytes to key; a row without decodable bytes silently falls back to initials (`photo.rs:826`). | **Reject the line and the row.** `avatars-sql` must not be given that line either. |
| Avatar blob whose declared MIME disagrees with its magic bytes | The route renders by decoding, not by the stored MIME; a wrong MIME is a lie in the row. | **Reject.** Do not "fix" the row silently. |
| Video source file absent from the storage export | `platform_videos` keeps only `bucketId`/`fileId`; there is no fallback source. | Import the row only with a **warning**, and block cutover until the source is present; playback is broken otherwise. |
| Video source stored only as ciphertext | The port has no envelope key for it; `storage-objects` needs plaintext to verify the historical signature. | **Not importable** unless decrypted out of band. Never put `open-ssl-key` or the instance key in a manifest. |
| Reference rendition `path` with no segment rows | The port has no rendition `path` column (`0107_videos.sql:53-86`); the path has nowhere to live and cannot resolve bytes. | **Not importable** as bytes; report the rendition. The row itself imports, but playback is empty. |
| Non-`ready` rendition / caption (`pending`, `started`, `ended`, `error`, `aborted`) | No bytes exist, and the port has no transcoder (`final-gaps.md` B6); a re-run cannot produce them. | Import the row for status fidelity; **do not require objects**. Mark the video as degraded in the report. |
| Packaged masters/playlists not in the export | No D1 row references them; the routes synthesize from `metadata` + segments when absent. | Optional. If present, import only at the canonical `outputs/...` keys; otherwise they would never be served. |
| Timeline image sheet without a `videosTimelines` row; or a `timeline.vtt` without any image row | The thumbnail route resolves rows, not filenames; the timeline route 404s with zero image sheets (`playback.rs:99-112`). | **Reject** an unaddressed sheet; **warn** on a VTT-only timeline. |
| Thumbnail resize / format conversion (`?width=`, `?output=`) | Not ported; returns 501 (`playback.rs:239-249`). | Serve the stored sheet as-is; do not promise derived sizes. |
| `platform_video_sequences` rows | Allocator state, not source data; writing it desynchronizes `next_sequence` (`videos/api.rs:next_sequence`). | **Never import.** `videos-sql` seeds it with `max()`. |
| Reference custom metadata, cache headers, content-disposition | No destination in the port's model; only HTTP content type is written. | Drop with a report entry; reject a manifest that tries to smuggle them. |
| File-token JWT secrets / presigned URL credentials | Signed with the target instance's keys; historical signatures do not verify after migration. | Not media data; storage tokens are imported with `legacy = 1` by `storage-sql`. Do not attempt to import reference signatures. |

## 9. Top 10 implementation tasks and risks

| # | Task | Files / change | Risk if skipped or done wrong |
|---|---|---|---|
| 1 | Register the two commands and usage text | `crates/fullboard/migration/src/main.rs:1364` usage, dispatch table; new `avatars_objects` / `videos_objects` modules | Commands are unreachable; operators keep using ad-hoc uploads with no coverage proof. |
| 2 | Implement the shared bundle writer | new module; reuse the staging/rename, `bundle.json`, deterministic JSON and 64-hex checks from `site_assets.rs` / `compute_archives.rs` | Two bespoke formats drift; verification cannot compare bundles. |
| 3 | Implement `avatars-objects` | read the `avatars-sql` stream; blob-root resolution; magic/size/MIME checks; key derivation; one object per owner | A row with missing or undecodable bytes silently falls back to initials — the exact failure B2 describes. |
| 4 | Implement `videos-objects` | rows + artifacts sidecar; key normalization; family coverage; reject cross-project/device paths | Rows publish while bytes 404, or a malicious path writes outside `videos/{project}/`. |
| 5 | Build the applier/verifier | `LocalWrangler` reuse; pre-GET digest + timestamp rule; PUT → GET → hash; per-project SQL batch | Blind `PUT` silently regresses a newer timeline/segment with an older export; no proof the object landed. |
| 6 | Harden the reference exporter contract | external dump script/docs: strip `/storage/videos`, stage `_photos` trees, emit the artifacts sidecar, freeze writes | Host-dependent paths and inconsistent row/byte snapshots make the import unrepeatable. |
| 7 | Add a D1 proof fixture | `fixtures/*-proof.mjs` style, applying both SQL halves plus object manifests to Miniflare and asserting counts/linkage | The generator passes but FK order, sizes or row coverage are wrong in D1. |
| 8 | Add an HTTP media proof | extend the `videos-api-proof.mjs` pattern: avatar render vs placeholder, segment range, caption/timeline/thumbnail, source token | Objects exist but the routes still 404 or serve the wrong bytes; no end-to-end gate. |
| 9 | Prove event suppression and phase order | outbox/delivery queries in the proof; run with `webhooks-sql` last; one batch per project | Eight triggers fan out historical `videos.*` events to imported webhooks — a delivery storm. |
| 10 | Add stale-object cleanup and a runbook | orphan queries for old avatar IDs and timeline sheets; prefix-scoped delete; document the verification window | R2 grows without bound and old avatars remain served after a re-import. |

Highest-risk items, in order: (1) silent avatar fallback, (2) stale bundle
overwriting newer video bytes, (3) outbox fan-out during `videos-sql`, (4)
non-ready renditions that can never be completed because there is no transcoder,
(5) an export that carries rendition paths but no segment rows.

---

## Implementation status — 2026-11-25

**Status: implemented and proven**, prepare-only as specified in §5. Both
commands are registered in `crates/fullboard/migration/src/main.rs` and live in
`crates/fullboard/migration/src/storage.rs`. The SQL halves (`avatars-sql`,
`videos-sql`) are unchanged.

### Command matrix

| Command | Arguments | Reads | Writes | Exit |
|---|---|---|---|---|
| `avatars-objects` | `<avatars-jsonl> <blob-root> <output-dir>` | the `avatars-sql` stream | `objects.jsonl`, `coverage.json`, `bundle.json`, `rejected.jsonl` | `0` clean; `1` rejected object / missing required object (diagnostic bundle written, no `bundle.json`); `2` bad arguments, unreadable manifest, malformed JSON, duplicate identity, unsupported family, plaintext object metadata |
| `videos-objects` | `<videos-jsonl> <artifacts-jsonl> <blob-root> <output-dir>` | the `videos-sql` stream + one artifact line per blob | same four files | same, plus `1` when readiness coverage is missing |

`objects.jsonl` is the exact R2 upload plan: `bucket` (`AVATARS` for photos,
`FILES` for video artifacts), `object_key`, local `path`, `sha256`, `size`,
`mime_type`, `family`, tenant and row provenance. Applying it is a
`r2 object put <bucket>/<object_key> --file <blob-root>/<path>
--content-type <mime_type>` per line; an applier must re-`get` and re-hash.
There is still no `avatars-objects-local` or `videos-objects-local` twin.

### Implemented behaviour

* `avatars-objects` re-reads the photo rows, enforces `1..=5 MiB`, the
  PNG/JPEG/WebP magic bytes against the declared MIME, the exact blob size and
  the two namespaced keys (`{project}/avatars/users/...`,
  `{project}/avatars/teams/...`). It warns, without failing, when `photoId` is
  not the port's 20-hex shape. Legacy `_photos/...` keys are never emitted.
* `videos-objects` cross-checks every row-addressed artifact against the
  `videos-sql` wrapper (video, rendition, caption, segment parent and project),
  derives keys from the row path under `videos/{project}/`, rejects
  `/storage/videos`, device URIs, `..`, empty segments and cross-project
  prefixes, and fails on missing readiness coverage: ready renditions without a
  media segment, ready captions with neither a full VTT nor segments, every
  caption/rendition segment row, and every timeline row with a path. The
  `manifest` family accepts only canonical `outputs/{output}/...` keys.
  A `timeline.vtt`-only video is a warning, not a failure.
* Only the HTTP content type is imported. A manifest carrying
  `customMetadata`, cache-control, content-disposition or any `open-ssl-*`
  envelope is refused before a bundle exists; the error names the field and
  never echoes its value. Imported objects stay plaintext, and the video source
  stays delegated to `storage-objects`/`storage-sql`.
* Families recognised as transcoder-dependent or row-less (`rendition`,
  `master`/`playlist`/`package`, `thumbnail`/`sprite`, `source`/`video`) fail
  with an explicit exit-2 message that names the supported alternative.
* Output is staged in a temporary sibling and renamed; the output directory
  must not exist and must not be inside the blob root. Two runs over the same
  input produce byte-identical files.

### Proof

`crates/fullboard/migration/fixtures/media-objects-proof.mjs` applies every D1
migration with `node:sqlite`, builds PNG/WebP/JPEG, HLS/DASH-like segment,
caption and timeline blobs in a temporary tree, and runs the real binary. It
passes 15 scenarios:

1. foreign keys reject an avatar before its user and a video before its project;
2. video children reject an unknown rendition parent;
3. avatar objects: two objects, namespaced keys, digest/size/MIME round-trip;
4. avatar rows resolve to their owners with no orphan;
5. `storage-objects` + `storage-sql` provide the video source and the object key
   matches `platform_storage_files`;
6. video objects: 8 objects across all five families, canonical master key;
7. video rows follow the bytes, ready coverage is complete and outbox/delivery
   tables stay empty;
8. a second run is byte-identical and changes no table count;
9. a checksum mismatch is rejected, writes no `bundle.json` and uploads nothing;
10. an avatar without `photo.path` is refused;
11. a declared MIME that disagrees with PNG magic is refused;
12. an artifact whose `rowId` has no row is refused;
13. a row path that names another project is refused;
14. a missing manifest file and a `rendition` family fail with exit 2;
15. `customMetadata`/`open-ssl-key` is refused in both commands and no valid
    bundle contains the secret marker.

Reproduce:

```bash
CARGO_TARGET_DIR=/tmp/opencode/media-import-target \
  cargo +1.99.1 build -p fullboard-migration --offline
node crates/fullboard/migration/fixtures/media-objects-proof.mjs \
  /tmp/opencode/media-import-target/debug/fullboard-migration
```

### Remaining limits

* The applier/verifier (§9 task 5) is not implemented: the proof simulates R2
  in memory. The pre-GET overwrite rule, stale-key cleanup and `rendition.size`
  diagnostics are still operator steps.
* No HTTP acceptance run (§7.4): avatars render, segment `Range`, caption,
  timeline and thumbnail routes are covered by the existing HTTP proofs only
  after the objects are uploaded for real.
* The proof applies migrations 0141's `INSERT ... SELECT ... ON CONFLICT`
  with a tautological `WHERE 1` **in memory only**, because SQLite requires a
  `WHERE` to parse that upsert form; the repository migration is not modified.
  Remove the workaround once the migration carries the clause.
* `videos-objects` validates metadata hygiene, not decode/playability; an
  accepted segment still needs the HTTP proof before cutover.
