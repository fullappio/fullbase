// Usage: node crates/fullboard/migration/fixtures/media-objects-proof.mjs <fullboard-migration binary>
//
// Applies every D1 migration to an in-memory SQLite database, then proves the
// two media object commands against real rows:
//
//   * avatars-objects / videos-objects emit a deterministic R2 upload plan;
//   * every planned object hashes, sizes and content types are recomputed;
//   * a simulated R2 bucket serves each planned key back byte for byte;
//   * avatars-sql / videos-sql map the same rows after the bytes exist;
//   * every required ready row has an object and every object resolves to a row;
//   * a second run is byte-identical and changes no table count;
//   * checksum, size, magic-byte and missing-manifest failures are explicit;
//   * foreign keys reject rows before their owners exist;
//   * plaintext object metadata (including the reference open-ssl envelope) is
//     refused and never echoed into a bundle or an error message.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { deflateSync } from "node:zlib";
import { fileURLToPath } from "node:url";

const [importer] = process.argv.slice(2);
if (!importer) {
  throw new Error("Usage: node media-objects-proof.mjs <fullboard-migration binary>");
}

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  let sql = readFileSync(resolve(migrations, file), "utf8");
  // 0141 inserts from a view with `INSERT ... SELECT ... ON CONFLICT`. SQLite
  // only parses that upsert form when the SELECT carries a WHERE clause, so
  // the file cannot be applied as written. It is unrelated to media; add a
  // tautological WHERE in this in-memory database only, leaving the repository
  // file and every other migration untouched. The rewrite is a no-op once the
  // migration itself gains the clause.
  if (file === "0141_project_metadata_secrets.sql") {
    sql = sql.replace(
      "  FROM platform_project_plaintext_secrets\nON CONFLICT",
      "  FROM platform_project_plaintext_secrets\n WHERE 1\nON CONFLICT",
    );
  }
  db.exec(sql);
}

const stamp = "2026-04-01T00:00:00.000+00:00";
const project = "media-proof";
const other = "media-other";
const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

const run = (args, input) =>
  spawnSync(importer, args, { encoding: "utf8", input, maxBuffer: 16 * 1024 * 1024 });
const expectStatus = (result, status, label) => {
  assert.equal(result.status, status, `${label}: expected exit ${status}, got ${result.status}\n${result.stderr}`);
  return result;
};
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

/* ------------------------------------------------------------------ blobs */

const work = mkdtempSync(join(tmpdir(), "fullboard-media-"));
const blobs = join(work, "blobs");

function crc32(bytes) {
  let table = [];
  for (let n = 0; n < 256; n += 1) {
    let value = n;
    for (let bit = 0; bit < 8; bit += 1) value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
    table[n] = value >>> 0;
  }
  let crc = 0xffffffff;
  for (const byte of bytes) crc = table[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function png(width, height, rgb) {
  const chunk = (type, data) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(type), data]);
    const digest = Buffer.alloc(4);
    digest.writeUInt32BE(crc32(body));
    return Buffer.concat([length, body, digest]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 2;
  const row = Buffer.alloc(1 + width * 3);
  for (let x = 0; x < width; x += 1) row.set(rgb, 1 + x * 3);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(row)),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

function webp(payload) {
  const header = Buffer.alloc(12);
  header.write("RIFF", 0, "ascii");
  header.writeUInt32LE(4 + payload.length, 4);
  header.write("WEBP", 8, "ascii");
  return Buffer.concat([header, payload]);
}

function jpeg(payload) {
  return Buffer.concat([Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46]), payload]);
}

function put(relative, bytes) {
  const path = join(blobs, relative);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, bytes);
  return bytes;
}

const userPhoto = put("_photos/media-user/0123456789abcdef0123", png(4, 4, [220, 40, 40]));
const teamPhoto = put("_photos_teams/media-team/0123456789abcdef0124", webp(Buffer.from("VP8 media-proof")));
const initBytes = put("videos/media-proof/rendition-hls/init.mp4", Buffer.from([0, 0, 0, 20, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d]));
const segmentBytes = put("videos/media-proof/rendition-hls/segment-1.m4s", Buffer.alloc(64, 7));
const captionBytes = put("videos/media-proof/caption-en/eng.vtt", Buffer.from("WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n"));
const captionSegment0 = put("videos/media-proof/caption-en/eng-0.vtt", Buffer.from("WEBVTT\n\n00:00.000 --> 00:00.500\nhel\n"));
const captionSegment1 = put("videos/media-proof/caption-en/eng-1.vtt", Buffer.from("WEBVTT\n\n00:00.500 --> 00:01.000\nlo\n"));
const sheetBytes = put("videos/media-proof/timeline-main/sheet.jpg", jpeg(Buffer.alloc(32, 9)));
const cueBytes = put("videos/media-proof/timeline-main/timeline.vtt", Buffer.from("WEBVTT\n\n00:00.000 --> 00:01.000\nsheet.jpg#xywh=0,0,160,90\n"));
const masterBytes = put("videos/media-proof/video-main/outputs/hls/master.m3u8", Buffer.from("#EXTM3U\n#EXT-X-VERSION:4\n"));
const sourceBytes = put("video/clip.mp4", Buffer.alloc(2048, 3));

/* ------------------------------------------------------------- manifests */

const avatarLines = [
  {
    kind: "user",
    projectId: project,
    photo: {
      ownerId: "media-user",
      photoId: "0123456789abcdef0123",
      mimeType: "image/png",
      size: userPhoto.length,
      path: "_photos/media-user/0123456789abcdef0123",
      updatedAt: stamp,
    },
  },
  {
    kind: "team",
    projectId: project,
    photo: {
      ownerId: "media-team",
      photoId: "0123456789abcdef0124",
      mimeType: "image/webp",
      size: teamPhoto.length,
      path: "_photos_teams/media-team/0123456789abcdef0124",
      updatedAt: stamp,
    },
  },
];
const avatarsJsonl = avatarLines.map((line) => JSON.stringify(line)).join("\n") + "\n";

const renditionSize = initBytes.length + segmentBytes.length;
const videosJsonl =
  JSON.stringify({
    projectId: project,
    profile: {
      $id: "profile-hd",
      $sequence: 1,
      $createdAt: stamp,
      $updatedAt: stamp,
      name: "720p",
      codec: "h264",
      width: 1280,
      height: 720,
      videoBitRate: 2500,
      audioBitRate: 128,
    },
    video: {
      $id: "video-main",
      $sequence: 1,
      $createdAt: stamp,
      $updatedAt: "2026-04-01T01:00:00.000+00:00",
      $permissions: ['read("any")'],
      bucketId: "videos",
      fileId: "source",
      name: "Launch demo",
      size: sourceBytes.length,
      format: "MPEG-4",
      duration: 1000,
      width: 1280,
      height: 720,
      videoCodec: "h264",
      videoBitRate: 2500,
      audioCodec: "aac",
      audioBitRate: 128,
      timelineStatus: "ready",
    },
    renditions: [
      {
        $id: "rendition-hls",
        $sequence: 1,
        $revision: 2,
        $createdAt: stamp,
        $updatedAt: "2026-04-01T01:00:00.000+00:00",
        videoId: "video-main",
        profileId: "profile-hd",
        output: "hls",
        codec: "h264",
        status: "ready",
        name: "1280X720@2500",
        width: 1280,
        height: 720,
        videoBitRate: 2500,
        audioBitRate: 128,
        targetDuration: "6",
        size: renditionSize,
        metadata: { hls: [{ id: 0 }], segment: "6" },
      },
    ],
    renditionSegments: [
      {
        $id: "segment-init",
        $sequence: 1,
        renditionId: "rendition-hls",
        streamId: 0,
        isInit: true,
        fileName: "init.mp4",
        path: "videos/media-proof/rendition-hls",
        duration: "",
      },
      {
        $id: "segment-1",
        $sequence: 2,
        renditionId: "rendition-hls",
        streamId: 0,
        isInit: false,
        fileName: "segment-1.m4s",
        path: "videos/media-proof/rendition-hls/",
        duration: "6",
      },
    ],
    captions: [
      {
        $id: "caption-en",
        $sequence: 1,
        $revision: 1,
        $createdAt: stamp,
        $updatedAt: "2026-04-01T01:00:00.000+00:00",
        videoId: "video-main",
        name: "English",
        code: "eng",
        default: true,
        status: "ready",
        targetDuration: "6",
        size: captionBytes.length,
        path: "videos/media-proof/caption-en/eng.vtt",
      },
    ],
    captionSegments: [
      {
        $id: "caption-segment-0",
        $sequence: 1,
        captionId: "caption-en",
        fileName: "eng-0.vtt",
        path: "videos/media-proof/caption-en",
        duration: "0.5",
      },
      {
        $id: "caption-segment-1",
        $sequence: 2,
        captionId: "caption-en",
        fileName: "eng-1.vtt",
        path: "videos/media-proof/caption-en",
        duration: "0.5",
      },
    ],
    timelines: [
      {
        $id: "timeline-sheet",
        $sequence: 1,
        videoId: "video-main",
        name: "thumbnails",
        path: "videos/media-proof/timeline-main/sheet.jpg",
        size: sheetBytes.length,
      },
      {
        $id: "timeline-cue",
        $sequence: 2,
        videoId: "video-main",
        name: "timeline.vtt",
        path: "videos/media-proof/timeline-main/timeline.vtt",
        size: cueBytes.length,
      },
    ],
  }) + "\n";

const artifactLines = [
  {
    projectId: project,
    family: "renditionSegment",
    videoId: "video-main",
    rowId: "segment-init",
    blob: "videos/media-proof/rendition-hls/init.mp4",
    mimeType: "video/mp4",
  },
  {
    projectId: project,
    family: "renditionSegment",
    videoId: "video-main",
    rowId: "segment-1",
    blob: "videos/media-proof/rendition-hls/segment-1.m4s",
    sha256: sha256(segmentBytes),
    size: segmentBytes.length,
    mimeType: "video/iso.segment",
  },
  {
    projectId: project,
    family: "caption",
    videoId: "video-main",
    rowId: "caption-en",
    blob: "videos/media-proof/caption-en/eng.vtt",
    mimeType: "text/vtt",
  },
  {
    projectId: project,
    family: "captionSegment",
    videoId: "video-main",
    rowId: "caption-segment-0",
    blob: "videos/media-proof/caption-en/eng-0.vtt",
    mimeType: "text/vtt",
  },
  {
    projectId: project,
    family: "captionSegment",
    videoId: "video-main",
    rowId: "caption-segment-1",
    blob: "videos/media-proof/caption-en/eng-1.vtt",
    mimeType: "text/vtt",
  },
  {
    projectId: project,
    family: "timeline",
    videoId: "video-main",
    rowId: "timeline-sheet",
    blob: "videos/media-proof/timeline-main/sheet.jpg",
    mimeType: "image/jpeg",
  },
  {
    projectId: project,
    family: "timeline",
    videoId: "video-main",
    rowId: "timeline-cue",
    blob: "videos/media-proof/timeline-main/timeline.vtt",
    mimeType: "text/vtt",
  },
  {
    projectId: project,
    family: "manifest",
    videoId: "video-main",
    output: "hls",
    objectPath: "video-main/outputs/hls/master.m3u8",
    blob: "videos/media-proof/video-main/outputs/hls/master.m3u8",
    mimeType: "application/x-mpegurl",
  },
];
const artifactsJsonl = artifactLines.map((line) => JSON.stringify(line)).join("\n") + "\n";

const writeText = (name, text) => {
  const path = join(work, name);
  writeFileSync(path, text);
  return path;
};
const avatarsFile = writeText("avatars.jsonl", avatarsJsonl);
const videosFile = writeText("videos.jsonl", videosJsonl);
const artifactsFile = writeText("artifacts.jsonl", artifactsJsonl);

const storageJsonl =
  JSON.stringify({
    kind: "bucket",
    projectId: project,
    bucket: {
      $id: "videos",
      $sequence: 1,
      $createdAt: stamp,
      $updatedAt: stamp,
      $permissions: [],
      name: "Videos",
      description: "",
      enabled: true,
      fileSecurity: false,
      maximumFileSize: 100000000,
      allowedFileExtensions: [],
      compression: "none",
      encryption: false,
      antivirus: false,
      transformations: false,
      stripMetadata: true,
      totalSize: sourceBytes.length,
    },
  }) +
  "\n" +
  JSON.stringify({
    kind: "file",
    projectId: project,
    file: {
      $id: "source",
      $sequence: 2,
      $createdAt: stamp,
      $updatedAt: stamp,
      $permissions: [],
      bucketId: "videos",
      name: "clip.mp4",
      folder: "",
      key: "video/clip.mp4",
      signature: createHash("md5").update(sourceBytes).digest("hex"),
      mimeType: "video/mp4",
      sizeOriginal: sourceBytes.length,
      sizeActual: sourceBytes.length,
      chunksTotal: 1,
      chunksUploaded: 1,
      encryption: false,
      compression: "none",
    },
    blob: join(blobs, "video/clip.mp4"),
  }) +
  "\n";

const output = (name) => join(work, `out-${name}`);
const avatarOut = output("avatars");
const videoOut = output("videos");

/* ----------------------------------------------------- helper assertions */

const count = (table, projectId = project) =>
  projectId
    ? db.prepare(`SELECT count(*) AS total FROM ${table} WHERE project_id=?`).get(projectId).total
    : db.prepare(`SELECT count(*) AS total FROM ${table}`).get().total;

const readObjects = (dir) =>
  readFileSync(join(dir, "objects.jsonl"), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
const readCoverage = (dir) => JSON.parse(readFileSync(join(dir, "coverage.json"), "utf8"));
const readRejected = (dir) =>
  readFileSync(join(dir, "rejected.jsonl"), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));

const blobFile = (object) => (isAbsolute(object.path) ? object.path : join(blobs, object.path));

const r2 = new Map();
function uploadPlan(dir, label) {
  const objects = readObjects(dir);
  objects.forEach((object) => {
    const bytes = readFileSync(blobFile(object));
    assert.equal(bytes.length, object.size, `${label}: ${object.object_key} size`);
    assert.equal(sha256(bytes), object.sha256, `${label}: ${object.object_key} digest`);
    assert.ok(object.mime_type && !object.mime_type.includes(";"), `${label}: ${object.object_key} content type`);
    const key = `${object.bucket}/${object.object_key}`;
    assert.ok(!r2.has(key), `${label}: duplicate planned R2 key ${key}`);
    r2.set(key, { bytes, mime: object.mime_type });
  });
  return objects;
}

function roundTrip(object) {
  const stored = r2.get(`${object.bucket}/${object.object_key}`);
  assert.ok(stored, `object ${object.bucket}/${object.object_key} was never uploaded`);
  assert.equal(sha256(stored.bytes), object.sha256);
  assert.deepEqual(stored.bytes, readFileSync(blobFile(object)));
  assert.equal(stored.mime, object.mime_type);
}

function checkBundle(dir, command) {
  const coverage = readCoverage(dir);
  const bundle = JSON.parse(readFileSync(join(dir, "bundle.json"), "utf8"));
  const objectsText = readFileSync(join(dir, "objects.jsonl"), "utf8");
  const objects = readObjects(dir);
  const lines = objectsText.trimEnd().split("\n");
  assert.equal(coverage.version, 1);
  assert.equal(coverage.command, command);
  assert.equal(coverage.objects, objects.length);
  assert.equal(coverage.bytes, objects.reduce((total, object) => total + object.size, 0));
  assert.equal(coverage.rejected, 0);
  assert.deepEqual(coverage.missing, []);
  assert.deepEqual(coverage.extra, []);
  assert.deepEqual(coverage.warnings, []);
  assert.equal(bundle.objects, coverage.objects);
  assert.equal(bundle.bytes, coverage.bytes);
  assert.equal(bundle["objects.jsonl"], sha256(readFileSync(join(dir, "objects.jsonl"))));
  assert.equal(bundle["coverage.json"], sha256(readFileSync(join(dir, "coverage.json"))));
  assert.equal(bundle.objects_digest, sha256(lines.join("\n")));
  assert.deepEqual([...objects].map((object) => object.object_key).sort(), objects.map((object) => object.object_key));
  return { coverage, bundle, objects };
}

function snapshot() {
  const tables = [
    "platform_user_photos",
    "platform_team_photos",
    "platform_video_profiles",
    "platform_videos",
    "platform_video_renditions",
    "platform_video_rendition_segments",
    "platform_video_captions",
    "platform_video_caption_segments",
    "platform_video_timelines",
    "platform_video_sequences",
    "platform_storage_buckets",
    "platform_storage_files",
    "platform_outbox",
    "platform_webhook_deliveries",
  ];
  return Object.fromEntries(tables.map((table) => [table, count(table, null)]));
}

try {
  /* ------------------------------------------------ foreign keys come first */
  const orphanAvatar = expectStatus(
    run(["avatars-sql"], JSON.stringify({
      kind: "user",
      projectId: project,
      photo: {
        ownerId: "missing-user",
        photoId: "ph-orphan",
        mimeType: "image/png",
        size: 10,
        updatedAt: stamp,
      },
    })),
    0,
    "avatars-sql orphan",
  ).stdout;
  assert.throws(() => db.exec(orphanAvatar), /FOREIGN KEY/i);

  const orphanVideo = expectStatus(
    run(["videos-sql"], JSON.stringify({
      projectId: other,
      video: {
        $id: "video-orphan",
        $sequence: 1,
        $createdAt: stamp,
        bucketId: "videos",
        fileId: "source",
        timelineStatus: "pending",
      },
    })),
    0,
    "videos-sql orphan project",
  ).stdout;
  assert.throws(() => db.exec(orphanVideo), /FOREIGN KEY/i);
  pass("owners and projects must exist before media rows");

  db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(project);
  db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(other);
  for (const userId of ["media-user"]) {
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs) VALUES(?,?,1,0,1,'{}')",
    ).run(project, userId);
  }
  db.prepare("INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,'Media team',?,?)").run(
    project,
    "media-team",
    stamp,
    stamp,
  );

  const orphanSegment = expectStatus(
    run(["videos-sql"], JSON.stringify({
      projectId: project,
      renditionSegments: [
        {
          $id: "segment-orphan",
          $sequence: 9,
          renditionId: "missing-rendition",
          streamId: 0,
          isInit: false,
          fileName: "orphan.ts",
          path: "videos/media-proof/orphan",
        },
      ],
    })),
    0,
    "videos-sql orphan rendition",
  ).stdout;
  assert.throws(() => db.exec(orphanSegment), /FOREIGN KEY/i);
  pass("video children reject an unknown parent");

  /* ------------------------------------------------------- avatar objects */
  expectStatus(
    run(["avatars-objects", avatarsFile, blobs, avatarOut]),
    0,
    "avatars-objects",
  );
  const avatarBundle = checkBundle(avatarOut, "avatars-objects");
  assert.equal(avatarBundle.objects.length, 2);
  const userObject = avatarBundle.objects.find((object) => object.family === "avatarUser");
  const teamObject = avatarBundle.objects.find((object) => object.family === "avatarTeam");
  assert.equal(userObject.object_key, `${project}/avatars/users/media-user/0123456789abcdef0123`);
  assert.equal(teamObject.object_key, `${project}/avatars/teams/media-team/0123456789abcdef0124`);
  assert.equal(userObject.bucket, "AVATARS");
  assert.equal(teamObject.bucket, "AVATARS");
  assert.equal(userObject.row_id, "media-user");
  assert.equal(teamObject.row_id, "media-team");
  assert.equal(userObject.row_updated_at, stamp);
  assert.equal(userObject.mime_type, "image/png");
  assert.equal(teamObject.mime_type, "image/webp");
  assert.deepEqual(avatarBundle.coverage.rows, { users: 1, teams: 1 });
  assert.ok(avatarBundle.objects.every((object) => !object.object_key.startsWith("_photos")));
  uploadPlan(avatarOut, "avatars");
  avatarBundle.objects.forEach(roundTrip);
  pass("avatars-objects plans the namespaced keys and verifies every byte");

  db.exec(expectStatus(run(["avatars-sql"], avatarsJsonl), 0, "avatars-sql").stdout);
  assert.equal(count("platform_user_photos"), 1);
  assert.equal(count("platform_team_photos"), 1);
  const userRow = db
    .prepare("SELECT * FROM platform_user_photos WHERE project_id=? AND user_id=?")
    .get(project, "media-user");
  assert.equal(userRow.photo_id, userObject.photo_id);
  assert.equal(userRow.mime_type, userObject.mime_type);
  assert.equal(userRow.size, userObject.size);
  assert.equal(userRow.updated_at, userObject.row_updated_at);
  assert.equal(
    db
      .prepare("SELECT count(*) AS total FROM platform_user_photos p LEFT JOIN platform_users u ON u.project_id=p.project_id AND u.id=p.user_id WHERE u.id IS NULL")
      .get().total,
    0,
  );
  assert.equal(
    db
      .prepare("SELECT count(*) AS total FROM platform_team_photos p LEFT JOIN platform_teams t ON t.project_id=p.project_id AND t.id=p.team_id WHERE t.id IS NULL")
      .get().total,
    0,
  );
  pass("avatar rows follow the objects and resolve to their owners");

  /* ------------------------------------------- storage source + object link */
  const storagePlan = expectStatus(run(["storage-objects"], storageJsonl), 0, "storage-objects")
    .stdout.trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
  assert.equal(storagePlan.length, 1);
  db.exec(expectStatus(run(["storage-sql"], storageJsonl), 0, "storage-sql").stdout);
  const sourceRow = db
    .prepare("SELECT object_key,state FROM platform_storage_files WHERE project_id=? AND bucket_id='videos' AND id='source'")
    .get(project);
  assert.equal(sourceRow.state, "ready");
  assert.equal(sourceRow.object_key, storagePlan[0].object_key);
  const sourceObject = { ...storagePlan[0], bucket: "FILES" };
  r2.set(`${sourceObject.bucket}/${sourceObject.object_key}`, {
    bytes: readFileSync(blobFile(sourceObject)),
    mime: sourceObject.mime_type,
  });
  roundTrip(sourceObject);
  pass("the video source is delegated to storage-objects and maps to platform_storage_files");

  /* ------------------------------------------------------- video objects */
  expectStatus(
    run(["videos-objects", videosFile, artifactsFile, blobs, videoOut]),
    0,
    "videos-objects",
  );
  const videoBundle = checkBundle(videoOut, "videos-objects");
  assert.equal(videoBundle.objects.length, 8);
  assert.deepEqual(videoBundle.coverage.families, {
    caption: 1,
    captionSegment: 2,
    manifest: 1,
    renditionSegment: 2,
    timeline: 2,
  });
  assert.deepEqual(videoBundle.coverage.rows, { renditionsReady: 1, captionsReady: 1, timelines: 2 });
  assert.deepEqual(videoBundle.coverage.missing, []);
  const master = videoBundle.objects.find((object) => object.family === "manifest");
  assert.equal(master.object_key, `videos/${project}/video-main/outputs/hls/master.m3u8`);
  assert.equal(master.bucket, "FILES");
  assert.equal(master.mime_type, "application/x-mpegurl");
  assert.ok(videoBundle.objects.every((object) => object.object_key.startsWith(`videos/${project}/`)));
  uploadPlan(videoOut, "videos");
  videoBundle.objects.forEach(roundTrip);
  pass("videos-objects plans every family under videos/{project} and verifies bytes");

  db.exec(expectStatus(run(["videos-sql"], videosJsonl), 0, "videos-sql").stdout);
  assert.equal(count("platform_video_profiles"), 1);
  assert.equal(count("platform_videos"), 1);
  assert.equal(count("platform_video_renditions"), 1);
  assert.equal(count("platform_video_rendition_segments"), 2);
  assert.equal(count("platform_video_captions"), 1);
  assert.equal(count("platform_video_caption_segments"), 2);
  assert.equal(count("platform_video_timelines"), 2);
  assert.deepEqual(
    db.prepare("SELECT kind,last_sequence FROM platform_video_sequences WHERE project_id=? ORDER BY kind").all(project)
      .map((row) => [row.kind, row.last_sequence]),
    [["caption", 1], ["rendition", 1], ["timeline", 2], ["video", 1]],
  );
  const requiredObjects =
    count("platform_video_rendition_segments") +
    db.prepare("SELECT count(*) AS total FROM platform_video_captions WHERE project_id=? AND status='ready' AND path<>''").get(project).total +
    count("platform_video_caption_segments") +
    db.prepare("SELECT count(*) AS total FROM platform_video_timelines WHERE project_id=? AND path<>''").get(project).total;
  assert.equal(requiredObjects, videoBundle.objects.filter((object) => object.family !== "manifest").length);
  assert.equal(
    db.prepare(
      "SELECT count(*) AS total FROM platform_videos v LEFT JOIN platform_storage_files f ON f.project_id=v.project_id AND f.bucket_id=v.bucket_id AND f.id=v.file_id AND f.state='ready' WHERE f.id IS NULL",
    ).get().total,
    0,
  );
  const rowFamilies = [
    ["platform_video_rendition_segments", "renditionSegment"],
    ["platform_video_captions", "caption"],
    ["platform_video_caption_segments", "captionSegment"],
    ["platform_video_timelines", "timeline"],
  ];
  for (const [table, family] of rowFamilies) {
    for (const object of videoBundle.objects.filter((entry) => entry.family === family)) {
      const row = db
        .prepare(`SELECT id FROM ${table} WHERE project_id=? AND id=?`)
        .get(project, object.row_id);
      assert.ok(row, `${family} ${object.row_id} has an object but no row`);
    }
  }
  assert.equal(count("platform_outbox", null), 0);
  assert.equal(count("platform_webhook_deliveries", null), 0);
  pass("video rows follow the bytes, every ready row is covered and no event escaped");

  /* ----------------------------------------------------------- idempotence */
  const before = snapshot();
  const avatarsAgain = output("avatars-again");
  const videosAgain = output("videos-again");
  expectStatus(run(["avatars-objects", avatarsFile, blobs, avatarsAgain]), 0, "avatars-objects again");
  expectStatus(run(["videos-objects", videosFile, artifactsFile, blobs, videosAgain]), 0, "videos-objects again");
  for (const file of ["objects.jsonl", "coverage.json", "bundle.json", "rejected.jsonl"]) {
    assert.deepEqual(
      readFileSync(join(avatarOut, file)),
      readFileSync(join(avatarsAgain, file)),
      `avatar bundle ${file} is not deterministic`,
    );
    assert.deepEqual(
      readFileSync(join(videoOut, file)),
      readFileSync(join(videosAgain, file)),
      `video bundle ${file} is not deterministic`,
    );
  }
  db.exec(expectStatus(run(["avatars-sql"], avatarsJsonl), 0, "avatars-sql again").stdout);
  db.exec(expectStatus(run(["videos-sql"], videosJsonl), 0, "videos-sql again").stdout);
  assert.deepEqual(snapshot(), before);
  assert.equal(count("platform_outbox", null), 0);
  assert.equal(count("platform_webhook_deliveries", null), 0);
  pass("re-import is byte-identical and idempotent");

  /* --------------------------------------------------------- rejections */
  const mismatchFile = writeText(
    "artifacts-mismatch.jsonl",
    JSON.stringify({
      projectId: project,
      family: "renditionSegment",
      videoId: "video-main",
      rowId: "segment-1",
      blob: "videos/media-proof/rendition-hls/segment-1.m4s",
      sha256: "0".repeat(64),
      mimeType: "video/iso.segment",
    }) + "\n",
  );
  const mismatchOut = output("mismatch");
  expectStatus(run(["videos-objects", videosFile, mismatchFile, blobs, mismatchOut]), 1, "checksum mismatch");
  assert.equal(readObjects(mismatchOut).length, 0);
  assert.ok(!readFileSync(join(mismatchOut, "rejected.jsonl"), "utf8").includes('"line":"' + "0".repeat(64) + '"'));
  const mismatch = readRejected(mismatchOut);
  assert.equal(mismatch.length, 1);
  assert.match(mismatch[0].reason, /sha256 .* does not match/);
  assert.ok(!existsSync(join(mismatchOut, "bundle.json")));
  pass("a checksum mismatch is rejected, never uploaded and never bundled");

  const missingPath = writeText(
    "avatars-missing-path.jsonl",
    JSON.stringify({
      kind: "user",
      projectId: project,
      photo: {
        ownerId: "media-user",
        photoId: "0123456789abcdef0123",
        mimeType: "image/png",
        size: userPhoto.length,
        updatedAt: stamp,
      },
    }) + "\n",
  );
  const missingPathOut = output("missing-path");
  expectStatus(run(["avatars-objects", missingPath, blobs, missingPathOut]), 1, "avatar without path");
  assert.match(readRejected(missingPathOut)[0].reason, /photo\.path is required/);
  assert.equal(readObjects(missingPathOut).length, 0);
  pass("an avatar object without a manifest path is refused");

  const magicFile = writeText(
    "avatars-magic.jsonl",
    JSON.stringify({
      kind: "user",
      projectId: project,
      photo: {
        ownerId: "media-user",
        photoId: "0123456789abcdef0123",
        mimeType: "image/jpeg",
        size: userPhoto.length,
        path: "_photos/media-user/0123456789abcdef0123",
        updatedAt: stamp,
      },
    }) + "\n",
  );
  const magicOut = output("magic");
  expectStatus(run(["avatars-objects", magicFile, blobs, magicOut]), 1, "avatar magic mismatch");
  assert.match(readRejected(magicOut)[0].reason, /disagrees with the image\/png bytes/);
  assert.equal(readObjects(magicOut).length, 0);
  pass("a MIME that disagrees with the image magic is refused");

  const missingRowFile = writeText(
    "artifacts-missing-row.jsonl",
    JSON.stringify({
      projectId: project,
      family: "renditionSegment",
      videoId: "video-main",
      rowId: "missing-segment",
      blob: "videos/media-proof/rendition-hls/segment-1.m4s",
      mimeType: "video/iso.segment",
    }) + "\n",
  );
  const missingRowOut = output("missing-row");
  expectStatus(run(["videos-objects", videosFile, missingRowFile, blobs, missingRowOut]), 1, "artifact without row");
  assert.match(readRejected(missingRowOut)[0].reason, /does not exist in the videos manifest/);
  assert.equal(readObjects(missingRowOut).length, 0);
  pass("an unaddressed video artifact is rejected instead of uploaded");

  const crossVideos = writeText(
    "videos-cross.jsonl",
    JSON.stringify({
      projectId: project,
      video: {
        $id: "video-cross",
        $sequence: 2,
        $createdAt: stamp,
        $updatedAt: stamp,
        bucketId: "videos",
        fileId: "source",
        timelineStatus: "pending",
      },
      renditions: [
        {
          $id: "rendition-cross",
          $sequence: 2,
          $createdAt: stamp,
          $updatedAt: stamp,
          videoId: "video-cross",
          profileId: "profile-hd",
          output: "hls",
          status: "ready",
        },
      ],
      renditionSegments: [
        {
          $id: "segment-cross",
          $sequence: 1,
          renditionId: "rendition-cross",
          streamId: 0,
          isInit: false,
          fileName: "segment.ts",
          path: "videos/media-other/rendition-cross",
        },
      ],
    }) + "\n",
  );
  const crossArtifacts = writeText(
    "artifacts-cross.jsonl",
    JSON.stringify({
      projectId: project,
      family: "renditionSegment",
      videoId: "video-cross",
      rowId: "segment-cross",
      blob: "videos/media-proof/rendition-hls/segment-1.m4s",
      mimeType: "video/mp2t",
    }) + "\n",
  );
  const crossOut = output("cross-project");
  expectStatus(run(["videos-objects", crossVideos, crossArtifacts, blobs, crossOut]), 1, "cross-project path");
  assert.match(readRejected(crossOut)[0].reason, /names another project/);
  assert.equal(readObjects(crossOut).length, 0);
  pass("a row path that names another project is refused");

  /* ------------------------------------------------------- hard failures */
  const missingManifest = run(["avatars-objects", join(work, "absent.jsonl"), blobs, output("absent")]);
  expectStatus(missingManifest, 2, "missing manifest");
  assert.match(missingManifest.stderr, /cannot read the avatar manifest/);

  const unsupportedFile = writeText(
    "artifacts-unsupported.jsonl",
    JSON.stringify({
      projectId: project,
      family: "rendition",
      videoId: "video-main",
      rowId: "rendition-hls",
      blob: "videos/media-proof/rendition-hls/segment-1.m4s",
      mimeType: "video/mp2t",
    }) + "\n",
  );
  const unsupported = run(["videos-objects", videosFile, unsupportedFile, blobs, output("unsupported")]);
  expectStatus(unsupported, 2, "unsupported family");
  assert.match(unsupported.stderr, /family rendition is not importable/);
  assert.match(unsupported.stderr, /transcoder/);
  pass("missing manifests and transcoder-dependent families fail explicitly");

  /* ------------------------------------------------------------ secrets */
  const secret = "c2VjcmV0LW9wZW5zc2wta2V5";
  const secretArtifact = writeText(
    "artifacts-secret.jsonl",
    JSON.stringify({
      projectId: project,
      family: "renditionSegment",
      videoId: "video-main",
      rowId: "segment-1",
      blob: "videos/media-proof/rendition-hls/segment-1.m4s",
      mimeType: "video/iso.segment",
      customMetadata: { "open-ssl-key": secret },
    }) + "\n",
  );
  const secretOut = output("secret");
  const secretResult = run(["videos-objects", videosFile, secretArtifact, blobs, secretOut]);
  expectStatus(secretResult, 2, "plaintext secret metadata");
  assert.match(secretResult.stderr, /customMetadata carries plaintext object metadata/);
  assert.ok(!secretResult.stderr.includes(secret), "the secret value leaked into the error");

  const secretAvatar = writeText(
    "avatars-secret.jsonl",
    JSON.stringify({
      kind: "user",
      projectId: project,
      photo: {
        ownerId: "media-user",
        photoId: "0123456789abcdef0123",
        mimeType: "image/png",
        size: userPhoto.length,
        path: "_photos/media-user/0123456789abcdef0123",
        updatedAt: stamp,
        customMetadata: { "open-ssl-key": secret },
      },
    }) + "\n",
  );
  const secretAvatarResult = run(["avatars-objects", secretAvatar, blobs, output("secret-avatar")]);
  expectStatus(secretAvatarResult, 2, "avatar plaintext secret metadata");
  assert.match(secretAvatarResult.stderr, /customMetadata carries plaintext object metadata/);
  assert.ok(!secretAvatarResult.stderr.includes(secret), "the avatar secret value leaked into the error");

  for (const dir of [avatarOut, videoOut, avatarsAgain, videosAgain]) {
    for (const file of ["objects.jsonl", "coverage.json", "bundle.json", "rejected.jsonl"]) {
      const text = readFileSync(join(dir, file), "utf8");
      for (const marker of ["open-ssl", "customMetadata", secret, "BEGIN PRIVATE KEY"]) {
        assert.ok(!text.includes(marker), `${file} leaked ${marker}`);
      }
    }
  }
  pass("plaintext object metadata is refused and no bundle carries a secret");

  console.log(`\nmedia objects proof: ${passed.length} scenarios passed`);
} finally {
  db.close();
  rmSync(work, { recursive: true, force: true });
}