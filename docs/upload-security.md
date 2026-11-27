# Upload Security Audit — Rust Worker

- **Date:** 2026-11-24
- **Scope:** Upload, MIME sniffing and multipart handling in `crates/fullboard/worker/src/**`, compared against the PHP reference in `src/Appwrite/**`, `app/config/storage/**` and `packages/storage/**`.
- **Method:** Static, read-only source review. No Rust, PHP, configuration, migration or existing documentation was changed. No deployment or live request was exercised.
- **Result:** **18 upload-relevant entry points** were inventoried across 8 families. Eight accept caller-supplied bytes directly; four fetch or copy bytes server-side; six consume an existing storage object or write a derived object. Twenty findings are recorded below; the highest 15 are summarised at the end.
- **Snapshot:** the working tree as of 2026-11-24. Some files in this tree are untracked/modified; function names are given next to line references so the findings survive small line shifts.
- **Document:** `docs/upload-security.md`.

Severity labels:

- **High** — confidentiality/integrity failure of a platform control, or unauthenticated availability impact.
- **Medium** — exploitable with an authenticated project caller and ordinary permissions, or a significant defense-in-depth bypass.
- **Low** — hardening, configuration drift, information exposure or limited availability impact.

---

## Executive summary

| # | Severity | Area | Finding |
|---|----------|------|---------|
| 1 | **High** | S3 | `request.bytes()` is read before authentication and without a stream cap; a headerless 100 MB body is buffered before the SigV4 check |
| 2 | **High** | S3 | S3 writes skip the reference `validateContent()` check and the Storage SVG sanitizer; only the filename extension is checked |
| 3 | **High** | Storage multipart | Chunks and the assembled object are stored in plaintext before the encryption key is checked and before encryption is applied |
| 4 | **Medium** | All uploads | Body-size prechecks trust `Content-Length`; requests without it buffer the whole runtime body before any size check |
| 5 | **Medium** | MIME policy | `signature_matches()` validates only 8 extensions and defaults to `true`; S3 validates none |
| 6 | **Medium** | MIME sniffing | MIME classification parses the entire text body as JSON, allowing memory amplification from a 20–32 MB upload |
| 7 | **Medium** | Migrations | JSON/CSV import materialises the whole file and runs synchronously with one D1 write per row |
| 8 | **Medium** | Metadata | `stripMetadata` silently leaves EXIF/GPS in HEIC, AVIF and TIFF uploads |
| 9 | **Medium** | SVG | The sanitizer's duplicate-attribute check is O(n²); SVG detection only inspects the first 2 KB, so long prologs bypass sanitisation |
| 10 | **Medium** | Abuse | Storage and avatar uploads have no per-user/IP/chunk rate limit, unlike the reference |
| 11 | **Medium** | Limits | `_APP_STORAGE_LIMIT` is ignored; bucket, default-bucket and S3 defaults are hard-coded at 30,000,000 bytes |
| 12 | **Low** | Delivery | PDF and Office types are inline MIME types; CSP does not reliably disable PDF JavaScript |
| 13 | **Low** | Migrations | Import decrypts the storage envelope but does not gunzip (or handle zstd), unlike the reference importer |
| 14 | **Low** | Filenames | Names allow `/`, `\`, `..`, bidi controls and unbounded length; `key` is `folder + name` |
| 15 | **Low** | R2 keys | Migration exports and avatar photos use `unique()` (28 random bits, no project prefix) as object keys, not `mutation_token()` |
| 16 | **Low** | Sites | Static deployments can publish `.git/`, `.npmrc`, `.aws/` and other sensitive dotfiles; only `.env*` is withheld |
| 17 | **Low** | Permissions | Storage file update accepts a `create` permission, which the reference file update does not |
| 18 | **Low** | Compute | Provider archive downloads buffer the whole response before checking `_APP_COMPUTE_SIZE_LIMIT` |
| 19 | **Low** | S3 | `aws-chunked` uses `offset + size` without checked arithmetic on a 32-bit wasm target |
| 20 | **Low** | Storage multipart | >20 MB multipart uploads are encrypted in one in-memory pass, while the reference skips encryption above its 20 MB buffer |

---

## 1. Upload-path inventory

The count below treats **entry points**, not families: the two Storage modes, the two avatar owners, the two compute resource kinds and the two import formats are distinct. Metadata-only writes (Storage file update, bucket create/update, S3 bucket create, avatar delete) are audited in later sections but are not counted as content uploads.

| # | Entry point | Bytes come from | Size / part controls | Validation | Object key |
|---|-------------|-----------------|----------------------|------------|------------|
| 1 | `POST /v1/storage/buckets/:bucketId/files` | multipart `file` | bucket `maximumFileSize`; single request hard cap 20,000,000 B | filename extension, MIME sniff, SVG sanitizer, metadata strip, gzip/encryption | random `fullboard/files/{16-byte token}` |
| 2 | same route with `Content-Range` | one 5 MiB multipart chunk | ≤10,000 chunks, 5 MiB alignment, `range.total` ≤ bucket max | SHA-256/length per part, duplicates, contiguous numbers, sum == total, R2 size | random `fullboard/files/{16-byte token}` |
| 3 | `PUT /v1/avatars/photo` | multipart `file` | 5,000,000 B | extension allowlist + PNG/JPEG/WebP magic | `_photos/{userId}/{photoId}` |
| 4 | `PUT /v1/avatars/teams/:teamId/photo` | multipart `file` | 5,000,000 B | same as #3 | `_photos_teams/{teamId}/{photoId}` |
| 5 | `POST /v1/functions/:functionId/deployments` | multipart `code` (`.gz`/`.gzip`) | 5 MiB parts; 32 MiB local part limit; `_APP_COMPUTE_SIZE_LIMIT` (default 30 MB) | gzip + tar decode limits; part SHA-256, count, sum, contiguous order | `compute-source/{unique}` |
| 6 | `POST /v1/sites/:siteId/deployments` | same as #5 | same as #5 | same as #5 | `compute-source/{unique}` |
| 7 | `POST /v1/functions/:id/deployments/template` | provider tarball | 30 MB after full download | tar/gzip limits; `rootDirectory` normalisation | `compute-source/*` assembled parts |
| 8 | `POST /v1/functions/:id/deployments/vcs` (and sites) | provider tarball | 30 MB after full download | tar/gzip limits; provider/reference validation | `compute-source/*` assembled parts |
| 9 | `POST /v1/functions/:id/deployments/duplicate` (and sites) | existing deployment parts | source manifest size | part count, size and SHA-256 re-verified | `compute-source/*` copies |
| 10 | `POST /v1/migrations/json/imports` | Storage file ID/object key | 20 MB (`IMPORT_LIMIT`), head size checked first | JSON array/object validation; `$id`, permissions, 2 MB row cap | existing object key |
| 11 | `POST /v1/migrations/csv/imports` | Storage file ID/object key | 20 MB, head size checked first | UTF-8, header validation, column count, per-cell conversion; 2 MB row cap | existing object key |
| 12 | `POST /v1/videos` | Storage file ID | bucket max re-checked against the file model | MIME prefix/suffix allowlist; ACL on bucket/file | existing object key |
| 13 | `POST /v1/videos/:videoId/captions` | Storage file ID | bucket max at upload only (no second size check) | MIME allowlist (`text/vtt`, `text/plain`, `application/x-subrip`); caption code/name | existing object key |
| 14 | `PUT /v1/s3/:bucket/:key` | raw PUT body | 32 MiB `MAX_PUT_BYTES`; bucket max; S3 buckets must be plaintext/no-compression/no-strip | filename extension only; no content validation, no SVG sanitizer | random `fullboard/files/{16-byte token}` |
| 15 | `PUT /v1/s3/:bucket/:key` with `x-amz-copy-source` | existing source object | destination bucket max; source must be readable | destination extension only; no content validation | random `fullboard/files/{16-byte token}` |
| 16 | `POST /v1/graphql` multipart `InputFile` | multipart file mapped into GraphQL variables | 20 MB total, ≤10 fields | re-sent as multipart to the normal Storage create action; Storage rules apply | random Storage key |
| 17 | `POST /v1/migrations/json/exports` / `csv/exports` | server-generated JSON/CSV | 20 MB / 5,000 rows | CSV formula escaping, filename sanitisation | `fullboard/migrations/{unique}` |
| 18 | `POST /v1/functions/:id/executions` | JSON request body | request create limit | function input is stored as JSON for the job | `function-execution-inputs/{project}/{execution}.json` |

Route registration points: `crates/fullboard/worker/src/storage.rs:68-107`, `crates/fullboard/worker/src/avatars/photo.rs:70-91`, `crates/fullboard/worker/src/project/compute.rs:63-140`, `crates/fullboard/worker/src/migrations.rs:58-68`, `crates/fullboard/worker/src/s3.rs:176-218`, `crates/fullboard/worker/src/graphql/transport.rs:27-79`.

### 1.1 Storage single request

`create()` in `crates/fullboard/worker/src/storage/files/upload.rs:34-343`:

1. Parses `Content-Range` with `ChunkRange::parse` (`upload_range.rs:11-48`).
2. Rejects an announced length above 20,000,000 + 65,536 before parsing the form (`upload.rs:51-55`). This is an optimisation, not the authoritative check.
3. Parses the multipart form (`upload.rs:56-62`) and derives the real size from `file.size()` (`upload.rs:63`).
4. Enforces bucket `maximumFileSize`, non-zero size, 20 MB single-request mode (`upload.rs:64-73`).
5. Applies the antivirus/compression exceptions (`upload.rs:74-83`), filename control-character check and extension allowlist (`upload.rs:84-90`), folder normalisation (`upload.rs:91-94`).
6. Resolves `fileId` / `x-appwrite-id` (`upload.rs:95-115`), file permissions (`upload.rs:116-148`).
7. Sniffs the MIME type from the bytes (`upload.rs:149-157`, `media_type()` at `upload.rs:370-422`). The client `Content-Type` is not trusted.
8. Sanitises detected SVG only (`upload.rs:158-169`); strips metadata for JPEG/PNG/GIF/WebP only (`upload.rs:170-185`).
9. Checks the encryption key before writing (`upload.rs:192-195`), optionally gzips and encrypts (`upload.rs:203-224`).
10. Reserves a D1 row, writes one random R2 key (`upload.rs:239-295`), re-authenticates the caller, and flips the row to `ready` (`upload.rs:296-342`).

The single-request path is careful: the key is checked before the R2 put, the MIME type is content-derived, and the file model's `signature` and `sizeOriginal` describe plaintext. The gaps are the body buffering (F-04), incomplete signature map (F-05), JSON sniffing (F-06), metadata coverage (F-08), SVG edge cases (F-09) and filename policy (F-14).

### 1.2 Storage multipart

`multipart::accept()` (`crates/fullboard/worker/src/storage/files/multipart.rs:71-112`) and `process()` (`:181-480`):

- `ChunkRange` requires `bytes <start>-<end>/<total>` with digits only, `start < total`, `end <= total`, `start % 5 MiB == 0`, `count <= 10,000`, and an end of either the true part end or `total` (`upload_range.rs:11-48`).
- A per-file D1 lease (`lock_token`, `lock_until_ms`) serialises writers; a 25 × 80 ms retry loop returns `429` if another chunk holds the lease (`multipart.rs:85-112`, `:153-179`).
- Part numbers are primary-keyed by `(object_key, number)`; `ON CONFLICT DO NOTHING` plus a SHA-256/length comparison makes an identical retry idempotent and a different retry `409` (`multipart.rs:226-261`).
- Chunk 1 supplies the assembled MIME type (`multipart.rs:262-275`).
- Completion requires every part to have an R2 ETag, `parts.len() == range.count`, contiguous numbers `1..N`, and `sum(length) == total` (`multipart.rs:293-329`); the completed R2 object must also report `total` (`multipart.rs:331-348`).
- Compression/encryption/ready-update happen only at completion (`multipart.rs:349-479`).

The duplicate/order/empty-part logic is sound. The security problem is where the bytes are written relative to encryption (F-03).

### 1.3 Avatars (user, team and console/team photo)

`crates/fullboard/worker/src/avatars/photo.rs`:

- Rejects `Content-Range` (`photo.rs:329-335`), caps `Content-Length` at 5 MB + 64 KB (`photo.rs:336-343`), parses the form (`photo.rs:344-352`), requires a `file` or GraphQL-indexed `0` part (`photo.rs:350`).
- Extension allowlist is `png`, `jpg`, `jpeg`, `webp` (`photo.rs:47-49`, `:353-359`).
- Size must be 1..5,000,000 (`photo.rs:360-363`).
- MIME is PNG/JPEG/WebP magic only, never the client header (`photo.rs:364-380`).
- The R2 key is `_photos/{userId}/{photoId}` or `_photos_teams/{teamId}/{photoId}` (`photo.rs:404-408`); the photo ID is `identifiers::unique()` (`photo.rs:414`).
- Writes use `AVATARS` when bound, otherwise `FILES` (`photo.rs:504-509`). Bytes are stored as uploaded; reads re-encode through `utopia_image` with `Limits { 50_000 × 50_000, 32 MiB }` (`avatars/generated.rs:249-258`).
- Console admin mode is the same team/user route: `admin_grant()` verifies project membership (`photo.rs:147-189`), then `user()`/`team()` dispatch. There is no separate console photo implementation.

The avatar path is the strongest of the byte-upload paths: content-derived MIME, hard size cap, no raw serving, bounded decode. Its weaknesses are the shared `unique()` key entropy (F-15) and no abuse limit (F-10).

### 1.4 Compute deployment archives

- Upload route: `project/compute/uploads.rs:43-299`. It requires a `.gz`/`.gzip` filename (`uploads.rs:100-104`), caps a request at 32 MiB (`uploads.rs:20,83-90`), derives total from `Content-Range` or the file size (`uploads.rs:105-115`), and checks `_APP_COMPUTE_SIZE_LIMIT` (`uploads.rs:107-112`).
- Parts are stored under `compute-source/{unique}` with a GC reservation (`uploads.rs:154-159`), then inserted with `number`, `object_key`, `sha256`, and `size` (`uploads.rs:197-210`). `platform_compute_upload_parts` has a primary key and a unique object key (`crates/fullboard/worker/migrations/0052_compute_source_uploads.sql`), so duplicate numbers cannot create two rows.
- `compute_builds::source()` re-verifies part count, order, size and SHA-256 before assembling (`compute_builds.rs:144-185`).
- `archive::Source::decode()` caps input at 32 MiB, expanded data at 40 MiB, entries at 512, and paths at 768 bytes; it accepts only UTF-8 regular files and directories (`compute_builds/archive.rs:11-81`). `normalize()` rejects absolute paths, empty components, `.`/`..`, backslashes and control characters (`archive.rs:203-209`).
- Remote template/VCS sources use the same decoder (`compute_builds.rs:22-24`, `project/compute/remote.rs:52-291`).
- Output selection filters `site_paths::withheld()` (`.env*`, `__opr`, `.extracted`, `code.tar*`) and normalises the output directory (`archive.rs:211-214`).

Traversal, symlink/hardlink, PAX-path, duplicate-path and decompression-bomb handling in this path is sound (see “No issue found”). The gaps are the full-body provider download (F-18) and dotfile publication (F-16).

### 1.5 Migrations JSON/CSV

`migrations::respond()` (`crates/fullboard/worker/src/migrations.rs:99-135`) authenticates before dispatch. `create_import()` (`migrations/transfer.rs:86-160`) resolves the target collection, then a Storage file (`transfer.rs:116-131`), validates the JSON body fields, creates a migration row and calls `run()` **inline** (`transfer.rs:157-159`).

`read_object()` (`transfer.rs:729-757`) now:

1. `head()`s the object and rejects `size > stored_limit()` before reading.
2. Opens the optional Storage encryption envelope from custom metadata and decrypts.

It does **not** check a compression algorithm or decompress. The reference copies/decrypts/decompresses before the migration worker parses the file (`src/Appwrite/Platform/Modules/Migrations/Http/Migrations/JSON/Imports/Create.php:152-178`). This is F-13.

Parsing is `json_rows()` (`transfer.rs:670-683`) and `csv_rows()` (`transfer.rs:685-727`), with `parse_csv()` at `transfer.rs:1519-1560`. Both materialise the whole file and all rows before writing anything. `store_row()` validates `$id`, permissions, attribute kinds and a 2 MB row limit (`transfer.rs:780-940`). CSV export escapes formula prefixes (`transfer.rs:1315-1327`). The memory/synchronous-execution issue is F-07.

### 1.6 Videos and captions

Both routes take an existing Storage file, not a new byte stream:

- `create_video()` checks the source file ACL, bucket max, and `source_mime_supported()` (`videos/api.rs:225-260`; `videos/storage.rs:70-129`).
- `create_caption()` checks the same ACL, a caption MIME (`text/vtt`, `text/plain`, `application/x-subrip`), an ISO 639-2 code and an allowed display name (`videos/api.rs:718-770`).
- Caption bytes are not parsed or executed server-side; playback serves fixed content types (`videos/playback.rs:740-899`).
- The source `mimeType` is the Storage model value. S3 can forge it (F-02), so a caller with S3 write can present arbitrary bytes as `video/mp4` or `text/vtt`. The port has no video transcoder in this tree, so the direct impact is deferred to whatever consumes the reference pipeline. Treat this as conditional.

### 1.7 S3 PUT and copy

`s3::respond()` (`crates/fullboard/worker/src/s3.rs:176-202`) reads the whole body, then dispatches. `put_object()` (`s3.rs:299-480`) performs:

1. `body.len() > MAX_PUT_BYTES` (32 MiB) (`s3.rs:308-310`).
2. Existing-object lookup or `new_object_path()` (folder validation, 1,024-byte name, no control characters) (`s3.rs:311-315`, `:1359-1366`).
3. `validate_file_constraints()`: bucket max and **filename extension only** (`s3.rs:317`, `:1396-1414`).
4. `validate_antivirus()`: refuses ≤20 MB writes when env scanning and bucket antivirus are enabled (`s3.rs:318`, `:1416-1421`).
5. MIME by client header, extension, then sniff (`s3.rs:319`, `:1424-1491`).
6. Random R2 key and a new Storage row (`s3.rs:321-480`).

`s3::copy_object()` (`s3.rs:1198-1224`) reads the source object and calls the same `put_object()`; destination validation is therefore extension-only too. The S3 bucket policy must have `encryption=false`, `compression=none` and `stripMetadata=false` (`s3.rs:252-269`), so S3 cannot write to a normal encrypted bucket. This limits the impact of F-02 but does not remove it.

### 1.8 GraphQL multipart

`graphql/transport.rs:27-79` caps a multipart GraphQL request at `MAX_UPLOAD + MAX_INPUT` (20 MB + 512 KB), limits mapped uploads to 10 fields and 20 MB total (`transport.rs:156-225`), and rebuilds a multipart request to the ordinary Storage action (`graphql.rs:319-325`, `transport.rs:240-268`). The Storage rules in §1.1 apply. The proxy adds no second byte validator, but it also exposes no new destination.

---

## 2. Findings

### F-01 — High — S3 reads the whole request body before authentication, without a stream cap

**Files:** `crates/fullboard/worker/src/s3.rs:176-194`, `:204-237`, `:38-39`.

```rust
// s3.rs:180-193
if matches!(method, Method::Put | Method::Post) {
    let declared = ...content-length...;
    if declared > MAX_PUT_BYTES as u64 + BODY_SLACK { ... }
}
let body = match request.bytes().await { ... };
// authentication happens later, inside route() -> Session::authenticate()
```

`request.bytes()` is unconditional for every method. Authentication (`s3.rs:236-237`) is only reached after the body has been buffered. The only pre-read limit is the declared `Content-Length`, and it is absent when the client uses chunked transfer encoding or deliberately omits the header. `MAX_PUT_BYTES` is checked only after `body` exists (`s3.rs:308`). A `GET` request is not subject to the `Put | Post` precheck at all.

**Exploit path**

1. Send `PUT /v1/s3/x/y` (or even `GET /v1/s3/x/y`) with `Transfer-Encoding: chunked` or no `Content-Length`.
2. Stream a body near the Workers request limit (100 MB) with no credentials.
3. The Worker copies the body into a `Vec<u8>` before `Session::open()`/`authenticate()`. The request then fails authentication, but the memory and CPU were already spent.

**Impact:** unauthenticated memory/CPU denial of service and invocation cost; repeated requests can exhaust the Worker instance and produce 5xx responses for legitimate traffic. No data is exposed.

**Fix:** enforce a hard maximum while reading (`request.stream()` with a byte counter, abort at `MAX_PUT_BYTES + slack`; return 413/`EntityTooLarge`). Check `Content-Length` for every method, not only PUT/POST. Verify SigV4 headers before materialising the body where the algorithm permits, or read at most the cap and only then verify the payload hash. Add a test for a headerless 100 MB `GET` and `PUT`.

---

### F-02 — High — S3 writes bypass MIME content validation and SVG sanitisation

**Files:** `crates/fullboard/worker/src/s3.rs:299-327`, `:1396-1414`, `:1424-1491`, `:1198-1224`; `crates/fullboard/worker/src/storage/files/upload.rs:152-168`, `:424-437`.

The reference gateway calls `validateContent()` for both PUT and copy (`src/Appwrite/Platform/Modules/S3/Http/S3/Base.php:464-477`, `:674`, and the copy path at `Create.php:218-225`). It sniffs the body with `finfo` and rejects a signed extension when the content does not match the allowed signature set.

The port's `put_object()` calls only `validate_file_constraints()` (size + extension) and `validate_antivirus()`. There is no `signature_matches()` call and no `sanitize_svg()`. `content_type()` trusts a non-empty client `Content-Type` for anything outside the five ambiguous values, and the resulting bytes are written to R2 unchanged.

**Exploit path**

1. Create a bucket whose `allowedFileExtensions` is `["png"]` (or use an unrestricted bucket).
2. `PUT /v1/s3/<bucket>/evil.png` with `Content-Type: text/html` and an HTML/JavaScript body, or `Content-Type: image/svg+xml` and an SVG containing `<script>`/event handlers.
3. Only `png` is checked. The body is stored raw with the attacker-selected `mimeType` and the same `platform_storage_files` row the Storage API reads.
4. The same bypass is available through `x-amz-copy-source`; `copy_object()` reuses `put_object()` and validates only the destination extension.

Direct browser navigation is partly contained: `delivery::send()` forces unknown types to `text/plain`, forces `image/svg+xml` to `Content-Disposition: attachment`, and sets `X-Content-Type-Options: nosniff` plus `Content-Security-Policy: script-src 'none';` (`storage/files/delivery.rs:180-203`). The S3 reader does the same (`s3.rs:980-1046`). The security loss is therefore **not an immediate platform-origin XSS**; it is a complete bypass of the bucket's documented content policy and of the SVG sanitizer for every consumer that downloads, embeds or re-serves the object (custom apps, CDN origins, mobile clients, malware distribution).

**Impact:** stored active content and extension-policy bypass in the same object store, with the platform's own sanitizer explicitly bypassed. Conditional on the S3 gateway being usable; the current tree's SigV4 comparison is hex-encoded (`s3/auth.rs:168-169`), so the previously reported “all signatures rejected” defect does not apply here.

**Fix:** make S3 use the same content pipeline as Storage: derive MIME from `media_type()`, enforce the complete `storage-formats.php` signature map when the extension is signed, run `sanitize_svg()` for SVG, reject mismatches, and apply the same rules in `copy_object()` and any future multipart completion. Add tests for `evil.png` containing HTML and for an SVG with a script.

---

### F-03 — High — Multipart uploads store plaintext chunks and a plaintext assembled object before encryption

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:192-238`; `crates/fullboard/worker/src/storage/files/multipart.rs:226-291`, `:331-345`, `:363-445`.

The single-request path checks the encryption key before the R2 write (`upload.rs:192-195`) and encrypts in memory (`upload.rs:212-224`). The multipart path does not:

1. `create()` passes the raw chunk bytes to `multipart::accept()` (`upload.rs:235-238`).
2. `process()` writes each chunk to the R2 multipart upload before looking at the bucket encryption policy (`multipart.rs:276-291`).
3. On the final chunk, it completes the multipart upload, producing a plaintext object at `object_key` (`multipart.rs:331-345`).
4. Only then does it read the policy, check `encryption::master_key()` (`multipart.rs:363-368`), and, if a key exists, read the whole plaintext back, encrypt it and overwrite the same key (`multipart.rs:394-442`).

The reference does the opposite: it creates the envelope before the transfer (`src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php:296-298`) and encrypts each chunk before it reaches storage (`Create.php:696-700`). The port's own comment at `upload.rs:196-202` acknowledges that chunks are stored as they arrive; the consequence was not carried through to key validation.

**Exploit path**

1. Use a bucket with `encryption=true` and upload a file with `Content-Range` (any file above 5 MiB requires this, and a client can force it for a smaller file).
2. Every chunk is written to R2 in plaintext. The completed multipart object is also plaintext until the last request performs the transform.
3. If the instance key is missing, rotated away, or fails during `Envelope::create()`, the final request returns 500/`encryption_key_missing` **after** the plaintext object has been assembled. The row remains `uploading` until GC; the plaintext object remains until the GC pass (`storage/gc.rs:18-58`).
4. Anyone with R2 read access (provider support, backup, misconfigured bucket, another application with the same R2 credentials) can read the plaintext chunks or object, defeating the bucket's encryption-at-rest promise.

**Impact:** confidentiality-at-rest failure for every multipart upload; the failure window is the entire upload plus the GC delay, and it is indefinite if GC stops. The “no key means fail closed” guarantee holds only on the single-request path.

**Fix:** create/validate the envelope in `multipart::accept()` before reserving the row, encrypt each part before `upload_part()` (the reference pattern), or stage ≤30 MB in memory and write once encrypted. On any finalisation error, abort the multipart upload and delete the object; do not leave plaintext at the final key. Add a test that a bucket with no key never creates an R2 object.

---

### F-04 — Medium — Body-size prechecks trust `Content-Length`; headerless requests buffer the full runtime body

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:51-62`; `crates/fullboard/worker/src/avatars/photo.rs:336-344`; `crates/fullboard/worker/src/project/compute/uploads.rs:83-91`; `crates/fullboard/worker/src/s3.rs:180-193`; `crates/fullboard/worker/src/migrations.rs:264-271`; `crates/fullboard/worker/src/storage/files.rs:174-181`; `crates/fullboard/worker/src/storage/buckets.rs:89`.

Every upload path performs its “too large” check on the optional `Content-Length` header and only afterwards calls `request.form_data()`, `request.bytes()` or `request.json()`. If the header is absent (chunked transfer) or lies small, the runtime parses/buffers the complete body first. The authoritative `file.size()` check runs after that allocation.

**Exploit path**

1. Authenticate with a bucket create permission (or use the unauthenticated S3 path in F-01).
2. Send `POST /v1/storage/buckets/<bucket>/files` with `Transfer-Encoding: chunked` and a ~100 MB multipart body; omit `Content-Length`. The Worker parses the form, then rejects `file.size() > 20 MB`.
3. Repeat against `PUT /v1/avatars/photo`, compute deployment uploads or a JSON endpoint (`storage/file update`, `storage bucket`, `migrations` body). Each request consumes the full body before rejection.

**Impact:** authenticated (S3 unauthenticated) memory/CPU exhaustion, 5xx responses, invocation cost. Not a limit bypass: the bytes are ultimately rejected.

**Fix:** require `Content-Length` for upload routes or read `request.stream()` with a hard cap and abort early; return 413 before parsing. Apply a global request-body limit to JSON endpoints (`migrations.rs:264-271`, `storage/files.rs:174-181`, `storage/buckets.rs:89`). Do not use `form_data()` on an unbounded stream.

---

### F-05 — Medium — MIME signature validation is incomplete in Storage and absent in S3

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:152-157`, `:424-437`; `crates/fullboard/worker/src/s3.rs:317-319`, `:1396-1414`; reference `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php:500-519`, `app/config/storage/formats.php`.

`signature_matches()` covers only `png`, `jpg`/`jpeg`, `gif`, `webp`, `pdf`, `svg`, `zip` and `mp4`; every other extension returns `true` (`upload.rs:424-437`). The reference's `storage-formats.php` signature map also covers `avif`, `bmp`, `heic`, `heif`, `ico`, `jfif`, `jpe`, `tif`, `tiff`, and it maps ambiguous container types (APK/JAR/font/zip) to the extension's declared MIME (`Create.php:502-519`). Rust does neither.

**Exploit path**

1. Create a bucket with `allowedFileExtensions=["heic"]` (or `tiff`, `avif`, `docx`, etc.).
2. Upload an HTML/JavaScript or executable payload named `photo.heic`.
3. `media_type()` returns `text/plain` or `application/octet-stream`; `signature_matches()` takes the `_ => true` arm; the upload is accepted. The bucket's extension allowlist has been bypassed.
4. In S3, even `png` is unchecked because no `signature_matches()` equivalent is called; any bytes pass an allowed extension.

**Impact:** bucket content-policy bypass, malware hosting and downstream content-type confusion. Direct platform-origin execution is blocked by delivery's `text/plain`/`nosniff` fallback, but the policy no longer means what it says, and any consumer that trusts the extension can be exposed.

**Fix:** load `storage-formats.php`'s `signatures` and `ambiguous` maps into the Worker, reject a signed extension when the sniffed MIME is not one of the allowed signatures, map ambiguous types to the extension MIME, and call the same function from S3 PUT/copy. Add one test per signature family, including a negative `heic`/`tiff` test.

---

### F-06 — Medium — MIME sniffing parses the entire text body as JSON

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:408-419`; `crates/fullboard/worker/src/s3.rs:1479-1488`.

After confirming that the body is valid UTF-8 and contains no NUL, `media_type()` calls `serde_json::from_str::<Value>(text)` just to decide whether the file is JSON. `s3::sniff()` does the same on a body of up to 32 MiB. The parsed `Value` is dropped immediately, but building it allocates a full tree first.

**Exploit path**

1. Upload a 20 MB valid JSON array of empty objects, numbers or short strings (`[{}, {}, ...]`) to a bucket that permits create.
2. The MIME check builds millions of `Value`/`Map`/`String` nodes before returning `application/json`. A 20 MB body can require well over 128 MB of transient memory.
3. Repeat; the Worker hits its memory limit and returns 5xx.

**Impact:** authenticated memory/CPU denial of service on Storage; S3 is worse because the body is read before authentication (F-01). S3 also runs the parse for any extensionless/unknown-extension body without a client type.

**Fix:** classify from a bounded prefix only (first non-whitespace byte `{`/`[`, or stop at 2 KB) and never parse the full body for MIME. If exact JSON validation is required, do it after the size limit on a separate bounded path.

---

### F-07 — Medium — Migration imports amplify memory and run synchronously

**Files:** `crates/fullboard/worker/src/migrations/transfer.rs:86-159`, `:570-610`, `:670-727`, `:1523-1564`; `crates/fullboard/worker/src/migrations.rs:264-271`.

`create_import()` calls `run()` inline (`transfer.rs:157-159`). `run()` selects `import()`, which calls `read_object()` (20 MB), then `json_rows()` or `csv_rows()`. `parse_csv()` stores one `String` per field in a `Vec<Vec<String>>`; a 20 MB body made of commas creates roughly ten million empty strings, each with `String` overhead, before any row is written. `csv_rows()` then scans all headers against all attributes (`transfer.rs:703-711`), an O(headers × attributes) pass. `json_rows()` parses the entire array into `Value` and then copies each object into a `BTreeMap`. `store_row()` performs one D1 insert per row in a serial loop.

**Exploit path**

1. Caller has `migrations.write`, the target collection's data-write scope and `files.read`.
2. Upload a 20 MB file of commas (or a 20 MB JSON array of empty objects) to Storage.
3. Start a JSON/CSV import. The request materialises all rows and then writes them one by one; a large source times out or OOMs, and the API request is held for the duration.

**Impact:** memory exhaustion, request timeout and worker instability; authenticated and project-scoped. Repeated imports can starve the Worker.

**Fix:** cap rows, columns, fields per row and JSON nesting before allocation; stream-parse CSV and insert in bounded batches; move the import to the scheduler/worker as the reference does and return 202 immediately. Add a test with a 20 MB comma file and a 20 MB JSON array.

---

### F-08 — Medium — `stripMetadata` leaves EXIF/GPS in HEIC, AVIF and TIFF

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:170-185`, `:458-469`; reference `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php:71-80`, `:532`.

`strip_metadata()` matches only `image/jpeg`, `image/png`, `image/gif` and `image/webp`; every other MIME returns `Ok(None)` and the bytes are stored unchanged (`upload.rs:458-469`). The reference's `METADATA_MIME_TYPES` includes `image/heic`, `image/heif`, `image/avif` and `image/tiff` and runs exiftool for all of them (`Create.php:71-80`, `:532`). The comment in the port documents the HEIF limitation, but the API does not warn the caller and the bucket policy is reported as applied.

**Exploit path**

1. Set `stripMetadata=true` on a bucket.
2. Upload a HEIC, AVIF or TIFF with GPS coordinates, device serial or other EXIF.
3. The upload succeeds, the model says `stripMetadata` is on, and the stored bytes retain the metadata.

**Impact:** privacy/compliance leak (location, device identifiers) despite an explicit bucket policy. Not a code-execution issue.

**Fix:** integrate a HEIF/TIFF metadata remover, or reject those formats when `stripMetadata=true` with a clear `501`/`400`, or make the model report that stripping was skipped. Do not silently accept. Add fixtures for each format.

---

### F-09 — Medium — SVG sanitizer is quadratic on attributes and only sees the first 2 KB

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:158-168`, `:411-414`, `:1021-1025`.

Two independent weaknesses:

1. **Quadratic duplicate check.** For every parsed element, the sanitizer compares each attribute against all previous attributes (`upload.rs:1021-1025`). A single `<svg>` with 50,000 unique attributes performs ~1.25 billion comparisons, well beyond a Worker CPU budget. The output-size cap does not bound this loop.
2. **2 KB detection window.** `media_type()` only looks for `<svg` in the first 2,048 characters (`upload.rs:411-414`). A valid SVG with a long XML comment, processing-instruction sequence or whitespace prolog (or UTF-16/NUL-containing content) is classified as `text/plain`/`application/octet-stream` and is stored **without sanitisation**. The multipart refusal at `upload.rs:158-164` has the same precondition.

**Exploit path**

- CPU: upload an SVG root with tens of thousands of unique attributes; the request spends its CPU budget in the duplicate scan and times out.
- Sanitizer bypass: upload an SVG whose `<svg` root starts after 2 KB of comments. It is stored as text/plain, unsanitised. If any consumer serves it by its `.svg` name (or sets the SVG type itself), script-bearing SVG is exposed. The platform's own view S3/Storage routes force text/plain or attachment, so this is defense-in-depth rather than immediate XSS.

**Impact:** authenticated CPU denial of service; a bypass of the sanitizer's intended coverage when content is re-served by a project application.

**Fix:** use a `HashSet` or reject above a small attribute-count cap; detect SVG from the filename and a bounded leading token (including XML prolog/comment skipping) rather than only `<svg` in 2 KB; sanitize whenever the extension is `svg` even if the sniff is text/plain; add a test with a 4 KB prolog and a 10,000-attribute document.

---

### F-10 — Medium — Storage and avatar uploads have no abuse/rate limit

**Files:** `crates/fullboard/worker/src/storage/files/upload.rs:34-343`; `crates/fullboard/worker/src/avatars/photo.rs:328-374`; reference `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php:100`, `src/Appwrite/Platform/Modules/Avatars/Http/Photo/Update.php:57`.

The reference labels file create with `Limit::attempts(['ip', 'method', 'url', 'userId', 'chunkId'], ...)` and avatar photo update with an IP/user limit. The Rust routes contain no `Limit`/abuse call; `access::require()` performs authentication and scope checks only. The only `429` in the upload area is the compute chunk lease retry (`project/compute/uploads.rs:390-395`).

**Exploit path**

1. A caller with a bucket create permission loops 20 MB single uploads, 5 MiB multipart chunks, or avatar replacements.
2. Each request creates D1 rows, R2 objects and GC work; there is no per-user/IP quota or backoff.
3. R2 storage cost, D1 row/GC backlog and Worker invocation cost grow with request count; a script can also occupy multipart locks.

**Impact:** cost/abuse and availability; not a confidentiality failure.

**Fix:** port the reference abuse limiter (the videos module already has a rate-limit helper) for Storage create and avatar update, keyed by IP, method, URL, user and `x-appwrite-id`. Add a project/bucket storage quota check against `totalSize`.

---

### F-11 — Medium — `_APP_STORAGE_LIMIT` is ignored; 30 MB is hard-coded

**Files:** `crates/fullboard/worker/src/storage/buckets.rs:17`, `:186-194`; `crates/fullboard/worker/src/migrations/transfer.rs:1467`; `crates/fullboard/worker/src/s3.rs:41`, `:1164`; `crates/fullboard/worker/src/storage/files/upload.rs:50-73`; reference `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Create.php:72`, `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php:209-212`.

The bucket endpoint validates `maximumFileSize` against the constant `DEFAULT_LIMIT = 30_000_000`, not `_APP_STORAGE_LIMIT`. Upload then trusts the bucket's stored value. A deployment that sets `_APP_STORAGE_LIMIT=5_000_000` still accepts 30 MB uploads; a deployment that raises it for a plan cannot raise the bucket cap. The default migration bucket and S3 bucket use the same constant.

**Exploit path:** set a low limit for cost/quota reasons; an authenticated caller uploads 30 MB anyway. Repeated uploads exceed the intended storage budget and can fill R2/origin quota.

**Impact:** configuration/compliance drift, cost, possible disk/quota exhaustion.

**Fix:** read `_APP_STORAGE_LIMIT` at bucket create/update and upload, cap the policy and default buckets against it, and add a test with a non-default env value.

---

### F-12 — Low — PDF and Office documents are served inline

**Files:** `app/config/storage/mimes.php:70` (PDF; Office types at `:43-60`); `crates/fullboard/worker/src/storage/files/delivery.rs:180-203`; `crates/fullboard/worker/src/s3.rs:980-1046`.

`application/pdf` is in the inline MIME list, so `delivery::send()` sets `Content-Type: application/pdf` and `Content-Disposition: inline`. `Content-Security-Policy: script-src 'none';` is attached, but PDF viewers (and Office handlers for the inline Office types) do not consistently enforce page CSP for embedded JavaScript or external actions. The reference behaves the same way (`Storage/Http/Buckets/Files/View/Get.php:140-180`), so this is not a port regression, but it is an active-content exposure.

**Exploit path:** upload a PDF with `/OpenAction` JavaScript or an external URI action; a victim opens the file view link; the browser's PDF viewer or an Office handler processes the file on the platform origin. Script execution in the platform origin is not guaranteed, but phishing and viewer exploitation are.

**Impact:** client-side risk/phishing; not a server compromise. Reference parity.

**Fix:** force `attachment` for `application/pdf` and Office/zip-based types, or serve them from a separate download origin; add `Content-Security-Policy: sandbox` (in addition to `script-src 'none'`). Document the decision.

---

### F-13 — Low — Migration import decrypts but does not decompress

**Files:** `crates/fullboard/worker/src/migrations/transfer.rs:729-757`; reference `src/Appwrite/Platform/Modules/Migrations/Http/Migrations/JSON/Imports/Create.php:152-178`.

`read_object()` opens the Storage encryption envelope and decrypts, but it never looks at the file's `algorithm`/`compression` model or the object metadata. A JSON/CSV file uploaded to a bucket with `compression=gzip` is stored as a gzip stream; after decryption the parser receives gzip bytes and reports “Invalid JSON/CSV import file”. The reference reads the file model and applies `GZIP`/`ZSTD` decompression before the migration worker parses it. The port supports gzip storage and gzip compression, so this is a concrete round-trip failure.

**Exploit path:** configure a bucket with `compression=gzip`, upload a valid CSV/JSON, start an import; the import fails. A user who needs imports disables compression, weakening storage policy. Encrypted exports in the current tree are written with `compression: "none"` (`transfer.rs:1425`), so exports round-trip; third-party files do not.

**Impact:** availability/integrity of migration imports; policy erosion. Not a code-execution issue.

**Fix:** inspect the Storage file model/object metadata, decrypt, then gunzip (and return a clear 501 for zstd, which this build does not support), exactly as the reference does. Add a compressed JSON/CSV import test.

---

### F-14 — Low — Filenames allow separators, dot segments, bidi controls and unbounded length

**Files:** `crates/fullboard/worker/src/storage/files.rs:250-252`; `crates/fullboard/worker/src/storage/files/upload.rs:84-90`, `:227-234`; `crates/fullboard/worker/src/s3.rs:1359-1366`; `crates/fullboard/worker/src/storage/files.rs:182`.

`valid_filename()` rejects only bytes `< 32` and `127`. It accepts `/`, `\`, `.`/`..` segments, Unicode bidi controls and any length. The upload model stores `"key": format!("{folder}{name}")` and exposes it; `normalize_folder()` protects only the folder, not the name. S3 `new_object_path()` adds a 1,024-byte limit and the same control-character check, but still accepts `..` and bidi controls. Storage update separately caps a new name at 128 characters while upload does not.

There is **no direct traversal today**: Storage/S3 R2 keys are random tokens, and S3 lookup matches the stored folder/name exactly. The risk is latent: any exporter, CDN origin, filesystem-backed adapter or client that treats `key` as a path can traverse or write outside its directory; bidi controls enable download-name spoofing (`invoice\u{202E}gnp.exe`); a 16 KB filename bloats D1/events/list responses.

**Exploit path:** upload a file named `../../evil.png` or `invoice\u{202E}gnp.exe`; a downstream consumer that joins `folder + name` onto a path can escape, and a human sees a spoofed extension in the download dialog.

**Impact:** latent path traversal in consumers, filename spoofing, minor storage bloat.

**Fix:** reject `/`, `\`, `.`/`..` components, C0/C1 controls and Unicode bidi/format controls (`U+202A`–`U+202E`, `U+2066`–`U+2069`); apply one maximum everywhere (the reference's unlimited name is not a reason to keep it); stop exposing the concatenated `key` or normalise it as a logical path.

---

### F-15 — Low — Migration/avatar R2 keys use low-entropy, non-project-prefixed `unique()`

**Files:** `crates/fullboard/worker/src/identifiers.rs:6-8`, `:20-31`; `crates/fullboard/worker/src/migrations/transfer.rs:1387-1388`; `crates/fullboard/worker/src/avatars/photo.rs:404-408`, `:414`.

Storage, S3, compute source and video keys use `mutation_token()` (16 random bytes) or a project-prefixed path. Two paths do not:

- `create_export_file()` uses `identifiers::unique()` for the file ID and `fullboard/migrations/{id}` as the R2 key. `unique()` appends only 7 hex characters (28 random bits); the rest is a predictable microsecond timestamp.
- Avatar photos use `unique()` as the photo ID inside `_photos/{userId}/{photoId}` / `_photos_teams/{teamId}/{photoId}`; the key is not project-prefixed.

A cross-tenant collision/overwrite requires the same microsecond and the same 28-bit random value (and, for avatars, the same custom user/team ID). This is unlikely, not impossible; keys that protect tenant data should not rely on it. The migration export key is directly derivable from the public file ID.

**Impact:** low-probability cross-tenant object overwrite/read if a collision occurs; weaker-than-necessary key unpredictability. Existing security review already flags the avatar namespace as a low-risk observation.

**Fix:** use `mutation_token()` for every R2 object key, prefix all keys with `project_id` (migrations and avatars), and keep public IDs separate from object keys.

---

### F-16 — Low — Static site deployments can publish `.git` and other sensitive dotfiles

**Files:** `crates/fullboard/site_paths.rs:15-21`; `crates/fullboard/worker/src/compute_builds/archive.rs:203-214`; `crates/fullboard/worker/src/compute_builds/artifacts.rs:141-197`.

`withheld()` blocks `.env*`, `__opr`, `.extracted`, `code.tar*`, `code.sqfs` and `code.gz`, but not `.git`, `.npmrc`, `.aws`, `.ssh`, `.docker` or other dotfiles. `Source::into_output()` filters only through `withheld()`; `static_site()` then writes every remaining path to the `SITES` bucket and records it as a public asset.

**Exploit path:** deploy a site archive that contains `.git/config` (common when a CI job tars a checkout) and set `outputDirectory` to `.` or a directory that contains it. The file is published at `/.git/config`; a remote URL containing an embedded token or a `.npmrc` registry token is then publicly readable.

**Impact:** credential/secret exposure from a user's own archive; the platform already blocks `.env`, so leaving `.git` is inconsistent. Not cross-tenant.

**Fix:** extend `withheld()` to VCS/CI credential paths (`.git`, `.npmrc`, `.aws`, `.ssh`, `.docker`, `.netrc`, `.pypirc`) or make publication upload an explicit allowlist. Add a deployment test asserting `.git/config` is absent from the asset set.

---

### F-17 — Low — Storage file update accepts a `create` permission

**Files:** `crates/fullboard/worker/src/storage/files.rs:195-199`; reference `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Update.php:108-113`.

`update()` calls `grants(value, actor, true)`. The `true` allows `create("role")` and expands `write("role")` to create+update+delete. The reference file update aggregates permissions against read/update/delete only; `create` is a bucket permission, not a file permission. A client can add `create("any")` to a file's `$permissions`; it does not grant bucket create, but it pollutes the ACL model and can mislead consumers that evaluate `create` on a file.

**Impact:** ACL semantics divergence; no direct privilege escalation found.

**Fix:** call `grants(value, actor, false)` in file update and test that `create("any")` is rejected while `read`/`update`/`delete` are accepted.

---

### F-18 — Low — Compute provider downloads buffer the whole body before the size check

**Files:** `crates/fullboard/worker/src/project/compute/remote.rs:327-350`.

`fetch()` calls `response.bytes().await` and only then compares `bytes.len()` to `_APP_COMPUTE_SIZE_LIMIT` (`remote.rs:345-348`). A provider tarball larger than 30 MB (or a slow/streaming response) is fully materialised first. The same helper fetches provider API JSON and repository metadata; those are small, but the tarball path is attacker-influenced through repository content.

**Exploit path:** an authenticated project developer triggers a template/VCS deployment whose provider archive is very large; the Worker buffers it before rejecting. Repeat for memory/CPU pressure.

**Impact:** availability/cost; authenticated and provider-dependent.

**Fix:** check `Content-Length` when present and stream the body with a 30 MB cap, aborting early; reuse the archive limit rather than a post-read check. Disable redirects or re-check the destination for token-bearing VCS requests (the existing security review already records the redirect/token concern).

---

### F-19 — Low — S3 `aws-chunked` can overflow `offset + size`

**Files:** `crates/fullboard/worker/src/s3.rs:1632-1648`.

`size_hex` may contain up to 8 hex digits (up to 4,294,967,295), and the decoder computes `offset + size` before slicing. On the wasm32 Worker target, `usize` is 32-bit; a nonzero offset plus a near-4 GB chunk size overflows. In a debug build this panics; in release it wraps and the subsequent slice range is invalid, producing a panic/500 rather than memory unsafety. The decoded body is also only compared to `MAX_PUT_BYTES` after `aws_chunked()` returns.

**Exploit path:** send a PUT with `content-encoding: aws-chunked` and a chunk header near `ffffffff` after a non-empty offset; the decoder panics or rejects with a 500. Authenticated (signature/payload check still applies).

**Impact:** request-level denial of service; no memory corruption.

**Fix:** use `checked_add` for `offset + size` and return `malformed`, cap each chunk to the remaining raw body (`payload.len() - offset`), and enforce `decoded.len() + size <= MAX_PUT_BYTES` before extending.

---

### F-20 — Low — >20 MB multipart encryption is an in-memory pass, unlike the reference

**Files:** `crates/fullboard/worker/src/storage/files/multipart.rs:394-442`; reference `src/Appwrite/Platform/Modules/Storage/Http/Buckets/Files/Create.php:529-534`.

For a multipart upload whose total is above 20 MB, the port reads the entire assembled object into `plain`, then `Envelope::encrypt()` allocates an output buffer of similar size (`multipart.rs:394-442`). Peak memory is roughly the R2 read, the plaintext buffer and the encrypted buffer (~90 MB for a 30 MB file), before framework and SQL overhead. The reference disables compression and **skips encryption** when `fileSize > APP_STORAGE_READ_BUFFER` (`Create.php:529-534`); the port comment deliberately says encryption is not skipped. This is a stronger confidentiality posture but a weaker memory posture, and it is a parity divergence.

**Impact:** repeated 30 MB multipart uploads to an encrypted bucket can OOM the Worker; authenticated.

**Fix:** stream-encrypt segment by segment to a new object (the envelope is already segmented), or align the >20 MB behaviour with the reference and document the choice. Do not hold plaintext, ciphertext and the R2 body simultaneously.

---

## 3. Reference comparison and bypass matrix

| Control | PHP reference | Rust Worker | Result |
|---------|---------------|-------------|--------|
| Bucket max | `_APP_STORAGE_LIMIT` / plan (`Buckets/Create.php:72`) | hard-coded 30 MB (`storage/buckets.rs:17`) | **Drift — F-11** |
| Single upload limit | up to bucket max (30 MB) | 20 MB single, multipart above (`upload.rs:26,71`) | stricter; compatibility change, not a bypass |
| Chunk size/alignment | 5 MiB chunks, no explicit alignment cap (`Create.php:251-257`) | 5 MiB alignment, 10,000 chunks (`upload_range.rs:34-43`) | stricter; no bypass |
| Duplicate part number | lock + metadata parts | PK + `ON CONFLICT` + SHA-256/length (`multipart.rs:226-261`) | sound |
| Chunk order / gaps | count distinct parts | contiguous `1..N`, sum == total (`multipart.rs:321-329`) | sound |
| MIME | `finfo`, allowed signatures (`Create.php:500-519`) | 8-entry magic map, default true (`upload.rs:424-437`) | **weaker — F-05** |
| Client Content-Type | ignored for REST; used by S3 | ignored for REST; trusted by S3 (`s3.rs:1424-1433`) | **S3 bypass — F-02** |
| SVG | no sanitizer; inline with CSP in reference | allowlist sanitizer; attachment | port stronger, but S3 bypass (F-02), 2 KB window (F-09) |
| Metadata strip | exiftool, HEIC/AVIF/TIFF included (`Create.php:532`) | JPEG/PNG/GIF/WebP only (`upload.rs:458-469`) | **gap — F-08** |
| Antivirus | ClamAV ≤20 MB (`Create.php:451-498`) | 501 for ≤20 MB, unscanned above; not wired elsewhere | **documented exception** |
| Compression | none/gzip/zstd, skipped >20 MB | none/gzip; zstd 501; skipped >20 MB | **documented exception** |
| Encryption | envelope before chunks, per-chunk encryption (`Create.php:296-298,696-700`) | single path correct; multipart plaintext until finalisation (`multipart.rs:276-445`) | **gap — F-03** |
| S3 content check | `validateContent()` (`Base.php:464-477,674`) | absent (`s3.rs:317-319`) | **bypass — F-02/F-05** |
| S3 copy check | destination `validateContent()` | absent (`s3.rs:1198-1224`) | **bypass — F-02** |
| Migration import | decrypt + decompress (`JSON/Imports/Create.php:152-178`) | decrypt only (`transfer.rs:729-757`) | **gap — F-13** |
| File update permission | read/update/delete (`Update.php:108-113`) | read/update/delete/create (`storage/files.rs:195-199`) | **drift — F-17** |
| Tar traversal | build excludes `.git`; archive extraction elsewhere | normalise rejects `..`, absolute, backslash; regular files only (`archive.rs:203-209`) | sound |
| Decompression bomb | external tar/build | 32 MiB input / 40 MiB expanded / 512 entries | sound |
| Site secrets | reference build excludes `.git` | `withheld` blocks `.env*` only (`site_paths.rs:15-21`) | **gap — F-16** |

### 3.1 Specific bypass attempts reviewed

- **Double extension** (`evil.php.png`): both implementations use the last ASCII dot; Rust then requires a PNG signature when `allowedFileExtensions` is non-empty. If the list is empty, the file is accepted with the sniffed MIME (`text/plain` for HTML), not with an executable type. No direct execution bypass in Storage. S3's missing content check makes the extension policy meaningless (F-02/F-05).
- **Null byte** (`x.png\0.html`): `valid_filename()` rejects bytes `< 32` (`storage/files.rs:250-252`), S3 `new_object_path()` does the same (`s3.rs:1359-1366`), and `Folder`/`normalize_folder` reject control bytes. No filename truncation or path split found.
- **Unicode**: a non-ASCII dot (`U+3002`) is not an ASCII extension separator, so a name with only that dot has no extension and is rejected when an allowlist is set. Bidi controls are accepted and can spoof the display name (F-14); they do not change the stored extension.
- **Content-type mismatch**: REST ignores the client part type and uses `media_type()`; S3 trusts the header and does not cross-check the body (`s3.rs:1424-1433`). Delivery's `requires_attachment()` checks both stored and overridden types, so a mismatched `Content-Type` cannot turn HTML into an inline document through the platform response — but the stored object and its model are wrong, and S3's extension policy is bypassed.
- **Empty parts**: Storage rejects `file.size() == 0` (`upload.rs:64`), `ChunkRange` derives a positive length and requires `file.size() == range.length` (`upload.rs:67-70`), compute rejects `range.total == 0` (`uploads.rs:110`), and the part tables have `length > 0`/`size > 0` checks. S3 permits a zero-byte object (standard S3); it is not executable and not a bypass.
- **Duplicate part numbers**: the part tables use `PRIMARY KEY (object_key, number)` / `(project_id, deployment_id, number)`. Storage selects the existing row, accepts the same SHA-256 as an idempotent retry, and returns `409` for different bytes (`multipart.rs:231-261`). Compute returns `429`/busy for different bytes (`compute/uploads.rs:121-133`). No duplicate/overwrite path found.
- **Checksum mismatch**: Storage computes SHA-256 and MD5 server-side for each part; a re-sent part with the same number but different bytes is rejected. The assembled signature is server-computed. Compute verifies each part's SHA-256 at build time (`compute_builds.rs:175-178`). S3 requires `x-amz-content-sha256` for header-authenticated requests (`s3/auth.rs:266-280`) but does not validate `Content-MD5`/`x-amz-checksum-*` for a plain PUT; this is standard reference behaviour, not a discovered bypass.
- **Path traversal**: Storage folder `.`/`..`/empty segments rejected (`upload.rs:356-367`); S3 folder same (`s3.rs:1369-1384`); tar paths normalised and restricted to regular files (`archive.rs:203-209`); site request paths decode each segment and reject `..` (`static_sites.rs:191-205`); video artifact keys require `videos/{project}/` and reject `..` (`videos/storage.rs:131-148`). The only residue is the Storage/S3 **filename** separator acceptance (F-14), which is not a traversal today because R2 keys are random tokens.
- **SVG**: no script/style/event/external `href`/external `url(...)`/`foreignObject`/DTD bypass found in the allowlist (`upload.rs:845-1156`); the issues are quadratic attributes, the 2 KB detection window and the S3 route (F-09, F-02).
- **Zip/tar**: no ZIP extraction anywhere in the reviewed upload paths. Compute accepts only gzip→tar and caps input/expanded bytes/files/paths; symbolic links, hard links and non-regular entries are rejected (`archive.rs:48-55`). No traversal or decompression bomb found.
- **Empty file / empty form**: Storage returns `storage_file_empty`/`storage_invalid_file_size`; avatars return `storage_file_empty`/`storage_invalid_file_size`; compute returns `storage_file_empty`/`deployment_invalid_file_size`. No default-size or zero-length execution path found.

---

## 4. Documented exceptions

These are accepted limitations of the Worker deployment, not silent bypasses. They should be documented in the bucket/deployment contract.

1. **Antivirus is not ported.** With `APP_STORAGE_ANTIVIRUS=enabled`, Storage returns `501` for a single request ≤20 MB and S3 returns `400` for a write ≤20 MB (`storage/files/upload.rs:74-77`, `s3.rs:1416-1421`). Above 20 MB both store unscanned, matching the reference's 20 MB scan threshold. Avatars, compute archives and migration imports never scan. The default `wrangler.toml` sets `APP_STORAGE_ANTIVIRUS="disabled"` (`crates/fullboard/worker/wrangler.toml:13`); a bucket's `antivirus: true` must not be read as a guarantee. Use an external scanner or require `antivirus=false`.
2. **Zstd is not supported.** A bucket with `compression="zstd"` returns `501` for uploads ≤20 MB; above 20 MB compression is skipped, as in the reference. Gzip is supported; stored zstd objects are returned as `501` rather than served raw (`storage/files/compression.rs:1-31`).
3. **The 20 MB read buffer applies to metadata stripping and compression.** The port strips only ≤20 MB and compresses only ≤20 MB, matching `APP_STORAGE_READ_BUFFER`. Encryption is the exception: the port encrypts >20 MB multipart uploads (F-20), while the reference skips them.
4. **S3 requires a plaintext, uncompressed, non-stripping bucket.** `s3::bucket()` rejects `encryption=true`, `compression!=none` or `stripMetadata=true` (`s3.rs:252-269`). This is a deliberate parity rule, not an upload bypass; it also limits F-02 to those buckets.

---

## 5. Relationship to the prior security review

The following findings in `docs/security-review.md` were re-checked against this tree and appear **closed** (the prior text is stale):

- Storage encryption placeholder key: `master_key_for()` now filters `your-secret-key` (`storage/files/encryption.rs:95-105`).
- S3 SigV4 hex comparison: `expected` is hex-encoded before comparison (`s3/auth.rs:168-169`).
- Migration exports written plaintext: `create_export_file()` creates and writes an envelope when a key exists (`migrations/transfer.rs:1387-1402`).
- Migration import reads the whole object before the 20 MB check: `read_object()` now `head()`s and checks `stored_limit()` before reading (`transfer.rs:729-757`).
- SVG responses lack CSP: Storage delivery forces SVG to attachment and sets CSP (`storage/files/delivery.rs:180-203`); avatar SVG responses remain a separate hardening item.

The prior review's VCS authorization, webhook, and migration-provider findings are outside this upload scope and were not re-adjudicated.

---

## 6. Top 15 risks

Ranked by combined likelihood and impact. Findings F-16–F-20 are lower-severity follow-ups and are not in this list.

| Rank | Finding | Severity | Risk | Primary fix |
|------|---------|----------|------|-------------|
| 1 | F-01 | **High** | Unauthenticated S3 request-body buffering before authentication | Stream with a hard cap; check `Content-Length` on every method; authenticate first |
| 2 | F-02 | **High** | S3 PUT/copy skips MIME policy and SVG sanitisation | Reuse `media_type()` + `signature_matches()` + `sanitize_svg()` in `put_object()` and `copy_object()` |
| 3 | F-03 | **High** | Multipart plaintext chunks/object before encryption | Validate the key before the first part; encrypt each part, or stage and write once encrypted |
| 4 | F-04 | **Medium** | Headerless body buffering on Storage/Avatars/Compute/JSON routes | Enforce a stream cap or require `Content-Length`; reject 413 early |
| 5 | F-05 | **Medium** | Incomplete Storage signature map; no S3 content check | Load the full `storage-formats.php` map and enforce it everywhere |
| 6 | F-06 | **Medium** | Full-body JSON parse during MIME sniffing | Classify from a bounded prefix; never parse the body for MIME |
| 7 | F-07 | **Medium** | Migration import memory amplification and synchronous execution | Cap rows/fields/columns; stream/batch; queue the import |
| 8 | F-08 | **Medium** | `stripMetadata` leaves GPS/EXIF in HEIC/AVIF/TIFF | Implement stripping or reject those formats under the policy |
| 9 | F-09 | **Medium** | SVG O(n²) attributes and 2 KB sanitizer window | Hash-set duplicate check; extension/prolog-aware SVG detection |
| 10 | F-10 | **Medium** | No Storage/avatar upload abuse limit | Port the reference per-IP/user/chunk limiter and quota |
| 11 | F-11 | **Medium** | `_APP_STORAGE_LIMIT` ignored | Read the env at bucket create/update/upload and cap defaults |
| 12 | F-12 | **Low** | PDF/Office inline active content | Force attachment/sandbox or separate download origin |
| 13 | F-13 | **Low** | Import does not decompress gzip/zstd | Apply the file's compression after decryption; 501 for zstd |
| 14 | F-14 | **Low** | Filename separators, bidi controls, unbounded length | Reject separators/dot segments/bidi; one common max |
| 15 | F-15 | **Low** | Low-entropy, non-project-prefixed migration/avatar keys | Use `mutation_token()` and a project prefix for every R2 key |

---

## 7. No issue found

The following areas were reviewed and no exploitable defect was found within the static scope. This list is deliberately narrower than “everything is safe”; see the findings above for the gaps.

- **Tar traversal and decompression bombs (compute).** `Source::decode()` caps input at 32 MiB, expanded output at 40 MiB and entries at 512; it accepts only UTF-8 regular files/directories, rejects symlinks/hardlinks/special entries, normalises paths, rejects empty/`.`/`..` components, backslashes, control characters and absolute paths, rejects duplicate/conflicting paths, verifies each entry's announced size and the total, and checks the gzip tail did not hit the cap (`compute_builds/archive.rs:27-81`, `:203-209`). No traversal or bomb bypass found.
- **Site path traversal.** Request paths are percent-decoded per segment, validated with `site_paths::valid_component()`, and asset lookup is exact (`static_sites.rs:191-205`). A path such as `../../x`, `%2e%2e%2f`, or a backslash component is rejected. The `.git` publication issue (F-16) is content selection, not traversal.
- **Multipart chunk order, gaps, duplicates and empty parts.** Alignment, 10,000-chunk cap, `(object_key, number)` primary key, `ON CONFLICT`, SHA-256/length comparison, contiguous `1..N`, sum == total and completed R2 size are all checked (`multipart.rs:226-348`). Identical retries are idempotent; different bytes return `409`/`429`.
- **Content-Length trust for size limits.** The early header checks are only optimisations; the authoritative checks use `file.size()`/actual bytes (`upload.rs:63-73`, `avatars/photo.rs:360-363`, `compute/uploads.rs:105-115`, `s3.rs:308-310`). No way to make a body larger than the policy limit pass was found; the issue is the buffering cost (F-04), not a size bypass.
- **SVG allowlist.** No `script`, `style`, event handler, external `href`/`xlink:href`, external `url(...)`, `data:text/html`, `data:image/svg`, `foreignObject`, DTD/entity declaration or external image/use reference survives `sanitize_svg()`; text and attribute values are re-escaped; duplicate attributes are rejected; nesting is capped at 512 and output at 2×+4096 (`upload.rs:845-1156`). The remaining issues are performance/detection (F-09), not an allowlist bypass.
- **Stored XSS through the Storage/S3 response.** Delivery forces any type outside `app/config/storage/mimes.php` to `text/plain`, forces `image/svg+xml` to attachment, sets `X-Content-Type-Options: nosniff`, and sets `Content-Security-Policy: script-src 'none';` (or `sandbox` for downloads) (`storage/files/delivery.rs:180-205`; `s3.rs:980-1046`). S3's `response-content-type`/`response-content-disposition` overrides cannot make HTML inline because `requires_attachment()` checks both the stored and overridden type. No direct platform-origin XSS was found through these response paths.
- **Avatar photo handling.** MIME is magic-only (PNG/JPEG/WebP), the extension is allowlisted, size is capped at 5 MB, and reads decode/re-encode with `50_000 × 50_000` and 32 MiB limits (`avatars/photo.rs:328-380`; `avatars/generated.rs:249-258`). A malicious JPEG/PNG with appended data is not served raw. No bypass found.
- **Storage encryption primitives.** AES-256-GCM segments with random per-file keys and nonces, AAD binding version/index/final flag, wrapped keys, per-object metadata, size checks and range decryption are implemented; the shipped `your-secret-key` placeholder is rejected (`storage/files/encryption.rs:95-105`, `:160-243`). The multipart ordering issue is F-03, not a primitive break. The former security-review placeholder finding is stale in this tree.
- **S3 SigV4 comparison.** The current verifier hex-encodes the HMAC and compares against the hex signature (`s3/auth.rs:168-169`), and header-signed requests bind the payload hash (`s3/auth.rs:266-280`). The former “all signatures rejected” finding in `docs/security-review.md` is stale in this tree. (This audit did not exercise a live signature.)
- **S3 key/path mapping.** Bucket IDs are `valid_id`, folders reject empty/`.`/`..` segments and control characters, object names are limited to 1,024 bytes, and R2 keys are random tokens (`s3.rs:1346-1414`). No path traversal into R2 or cross-project lookup found.
- **Storage GC / deleted-object cleanup.** D1 triggers enqueue deleted or expired upload rows, multipart abort rows and object keys; the collector checks that no file, compute part or archive still references a key before deleting (`storage/gc.rs:18-58`; `migrations/0013_storage.sql:70-85`, `0014_storage_multipart.sql:18-28`). No orphan/use-after-delete path found, though the GC backlog is part of F-10.
- **Migration row validation.** `$id` is `valid_id`, permissions are parsed and validated, attribute kinds are validated, CSV formula prefixes are escaped on export, filenames are sanitised, and a row payload is capped at 2 MB (`migrations/transfer.rs:780-940`, `:1318-1330`, `:1357-1366`). No SQL injection or formula-injection path found in the reviewed code.
- **Videos/captions ACLs.** `source_file()` applies bucket/file security and project scope (`videos/storage.rs:70-129`); caption MIME/code/name are allowlisted and artifact keys require `videos/{project}/` with no `..` (`videos/storage.rs:131-148`; `videos/api.rs:718-770`). No cross-tenant path found; the S3-forged MIME caveat is F-02.
- **Compute manifest integrity.** Part count, contiguous numbering, per-part size/SHA-256 and total size are re-verified before assembly (`compute_builds.rs:144-185`); duplicate deployment copies re-verify the same fields (`project/compute/duplicates.rs:80-140`). No manifest bypass found.
- **Filename header injection.** `Content-Disposition` replaces control characters, quotes and backslashes, and percent-encodes `filename*` (`storage/files/delivery.rs:183-198`; `s3.rs:1048-1065`). Bidi spoofing remains (F-14), but CRLF/quote injection was not found.

## 8. Owner decision on upload policy (2026-11-27)

`docs/product-decisions.md` #4 settles the two client-visible differences the A/B campaign
found in `scenarios/storage-upload-policy.json`:

- **Corrupted images are aligned with the reference.** When a bucket asks for metadata
  removal and the JPEG/PNG/GIF/WebP container cannot be parsed, the upload is stored with
  its original bytes and answered **201**, as `Buckets/Files/Create.php::stripMetadata()`
  does when exiftool fails (it logs and returns `null`). Before this change the Worker
  refused it with `400 storage_invalid_file`. The bytes are not decoded or served
  differently because of this: delivery keeps `nosniff`, the CSP and the MIME rules of §7.
- **SVG sanitizing is kept as a security divergence.** The reference stores SVG as
  uploaded; the Worker keeps `sanitize_svg()` and its refusal of DTD/entity documents, so
  stored-XSS protection is not traded for parity. The SVG scenarios (`svg_sanitized`,
  `svg_safe`, `svg_doctype`) therefore stay A/B differences by decision; see LIM-89 in
  `docs/known-limitations.md`. Findings F-02 (S3 bypass) and F-09 still apply.
