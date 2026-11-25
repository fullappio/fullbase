// Usage: node crates/fullboard/migration/fixtures/videos-api-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { resolve } from "node:path";
import { createRequire } from "node:module";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node videos-api-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const bundleEntry = resolve(bundle, "index.js");
const project = "videos-proof";
const otherProject = "videos-other";
const key = "standard_synthetic_videos_api_key";
const readonlyKey = "standard_synthetic_videos_readonly_key";
const playKey = "standard_synthetic_videos_play_key";
const otherKey = "standard_synthetic_videos_other_key";
const keyScopes = ["videos.read", "videos.write", "videos.play", "files.read", "files.write"];
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "videos-api-proof:" + scenario, status: "passed" });

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: bundleEntry },
      { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
    ],
    modulesRoot: resolve(bundle),
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "videos-proof-events" },
    queueConsumers: { "videos-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-videos-proof-key",
    },
  }),
);

let db;
let r2;

function digest(value) {
  return createHash("sha256").update(value).digest("hex");
}

async function run(sql, args = []) {
  let statement = db.prepare(sql);
  if (args.length) {
    statement = statement.bind(...args);
  }
  return statement.run();
}

async function first(sql, args = []) {
  let statement = db.prepare(sql);
  if (args.length) {
    statement = statement.bind(...args);
  }
  return statement.first();
}

async function request(method, path, { json, headers = {}, status = 200, projectId = project, apiKey = key } = {}) {
  const merged = { "x-appwrite-project": projectId, "x-appwrite-key": apiKey, ...headers };
  let body;
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: merged, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  const contentType = response.headers.get("content-type") || "";
  return { response, text, data: text && contentType.includes("json") ? JSON.parse(text) : null };
}

function query(method, attribute, values) {
  const payload = { method, values };
  if (attribute !== undefined) {
    payload.attribute = attribute;
  }
  return "queries=" + encodeURIComponent(JSON.stringify(payload));
}

async function seedProject(id, apiKey, scopes) {
  await run("INSERT OR IGNORE INTO platform_projects (id) VALUES (?)", [id]);
  await run(
    "INSERT INTO platform_project_keys (project_id, secret_digest, scopes) VALUES (?, ?, ?) " +
      "ON CONFLICT (project_id, secret_digest) DO UPDATE SET scopes = excluded.scopes",
    [id, digest(apiKey), JSON.stringify(scopes)],
  );
}

async function seedBucket(id, { maximumFileSize = 10_000_000, enabled = true, fileSecurity = false } = {}) {
  const generation = `generation-${id}`;
  await run(
    "INSERT INTO platform_storage_buckets (project_id, id, generation, policy_revision, response) VALUES (?, ?, ?, 0, ?)",
    [
      project,
      id,
      generation,
      JSON.stringify({
        $id: id,
        name: id,
        enabled,
        fileSecurity,
        maximumFileSize,
        allowedFileExtensions: [],
        compression: "none",
        encryption: false,
        antivirus: false,
        transformations: true,
        $permissions: [],
        $createdAt: "2026-01-01T00:00:00.000Z",
        $updatedAt: "2026-01-01T00:00:00.000Z",
      }),
    ],
  );
  return generation;
}

async function seedFile(bucketId, generation, fileId, { name, mimeType, size = 1024, permissions = [] }) {
  await run(
    "INSERT INTO platform_storage_files (project_id, bucket_id, bucket_generation, id, object_key, state, " +
      "reserved_until_ms, response) VALUES (?, ?, ?, ?, ?, 'ready', 0, ?)",
    [
      project,
      bucketId,
      generation,
      fileId,
      `videos-proof/${project}/${bucketId}/${fileId}`,
      JSON.stringify({
        $id: fileId,
        bucketId,
        $permissions: permissions,
        name,
        mimeType,
        sizeOriginal: size,
        sizeActual: size,
      }),
    ],
  );
}

async function seedProfile(id, codec, width, height, videoBitRate, audioBitRate) {
  await run(
    "INSERT INTO platform_video_profiles (project_id, id, name, codec, video_bit_rate, audio_bit_rate, " +
      "width, height, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    [
      project,
      id,
      id,
      codec,
      videoBitRate,
      audioBitRate,
      width,
      height,
      "2026-01-01T00:00:00.000Z",
      "2026-01-01T00:00:00.000Z",
    ],
  );
}

async function putArtifact(path, bytes, contentType) {
  await r2.put(`videos/${project}/${path}`, bytes, { httpMetadata: { contentType } });
}

try {
  db = await runtime.getD1Database("PLATFORM");
  r2 = await runtime.getR2Bucket("FILES");

  for (const id of [project, otherProject]) {
    await run("DELETE FROM platform_projects WHERE id = ?", [id]);
  }
  await seedProject(project, key, keyScopes);
  await seedProject(project, readonlyKey, ["videos.read"]);
  await seedProject(project, playKey, ["videos.play"]);
  await seedProject(otherProject, otherKey, ["videos.read", "videos.write", "videos.play"]);

  const sourceGeneration = await seedBucket("source");
  await seedFile("source", sourceGeneration, "clip", { name: "clip.mp4", mimeType: "video/mp4", size: 1024 });
  await seedFile("source", sourceGeneration, "clip2", { name: "clip2.mp4", mimeType: "video/mp4", size: 2048 });
  await seedFile("source", sourceGeneration, "notes", { name: "notes.txt", mimeType: "text/plain", size: 12 });
  await seedFile("source", sourceGeneration, "captions", { name: "captions.vtt", mimeType: "text/vtt", size: 128 });
  const smallGeneration = await seedBucket("small", { maximumFileSize: 10 });
  await seedFile("small", smallGeneration, "too-big", { name: "too-big.mp4", mimeType: "video/mp4", size: 20 });
  await seedProfile("profile-h264", "h264", 640, 360, 890, 64);
  await seedProfile("profile-hevc", "hevc", 1280, 720, 3000, 128);
  await seedProfile("profile-vp9", "vp9", 1920, 1080, 4500, 192);

  const created = await request("POST", "/videos", {
    status: 201,
    json: { bucketId: "source", fileId: "clip", name: "Launch demo" },
  });
  const video = created.data;
  assert.equal(video.name, "Launch demo");
  assert.equal(video.size, 1024);
  assert.equal(video.timelineStatus, "pending");
  assert.equal(video.timelineError, "");
  assert.deepEqual(video.$permissions, []);
  assert.ok(video.$id);
  assert.ok(video.$createdAt);
  passed("create_video_matches_reference_model");

  const fetched = await request("GET", `/videos/${video.$id}`);
  assert.equal(fetched.data.$id, video.$id);
  assert.equal(fetched.data.timelineStatus, "pending");
  passed("get_video");

  const updated = await request("PUT", `/videos/${video.$id}`, { json: { name: "Renamed demo" } });
  assert.equal(updated.data.name, "Renamed demo");
  assert.equal(updated.data.$id, video.$id);
  passed("update_video");

  const second = await request("POST", "/videos", {
    status: 201,
    json: { bucketId: "source", fileId: "clip2" },
  });
  assert.equal(second.data.name, "clip2.mp4");
  passed("create_video_defaults_name_to_source_file");

  const firstPage = await request("GET", `/videos?${query("limit", undefined, [1])}`);
  assert.equal(firstPage.data.total, 2);
  assert.equal(firstPage.data.videos.length, 1);
  const firstId = firstPage.data.videos[0].$id;
  const secondPage = await request(
    "GET",
    `/videos?${query("limit", undefined, [1])}&${query("cursorAfter", undefined, [firstId])}`,
  );
  assert.equal(secondPage.data.total, 2);
  assert.equal(secondPage.data.videos.length, 1);
  assert.notEqual(secondPage.data.videos[0].$id, firstId);
  const filtered = await request("GET", `/videos?${query("equal", "name", ["Renamed demo"])}`);
  assert.equal(filtered.data.total, 1);
  assert.equal(filtered.data.videos[0].name, "Renamed demo");
  passed("list_videos_pagination_and_filters");

  const foreign = await request("GET", `/videos/${video.$id}`, {
    status: 404,
    projectId: otherProject,
    apiKey: otherKey,
  });
  assert.equal(foreign.data.type, "video_not_found");
  const foreignList = await request("GET", "/videos", { projectId: otherProject, apiKey: otherKey });
  assert.equal(foreignList.data.total, 0);
  passed("project_isolation");

  const deniedWrite = await request("POST", "/videos", {
    status: 401,
    apiKey: readonlyKey,
    json: { bucketId: "source", fileId: "clip" },
  });
  assert.equal(deniedWrite.data.type, "general_unauthorized_scope");
  assert.match(deniedWrite.data.message, /videos.write/);
  const deniedRead = await request("GET", `/videos/${video.$id}`, { status: 401, apiKey: playKey });
  assert.equal(deniedRead.data.type, "general_unauthorized_scope");
  assert.match(deniedRead.data.message, /videos.read/);
  passed("scopes_are_enforced");

  const invalidMime = await request("POST", "/videos", {
    status: 400,
    json: { bucketId: "source", fileId: "notes" },
  });
  assert.equal(invalidMime.data.type, "video_not_valid");
  const missingFile = await request("POST", "/videos", {
    status: 404,
    json: { bucketId: "source", fileId: "missing" },
  });
  assert.equal(missingFile.data.type, "storage_file_not_found");
  const missingBucket = await request("POST", "/videos", {
    status: 404,
    json: { bucketId: "missing-bucket", fileId: "clip" },
  });
  assert.equal(missingBucket.data.type, "storage_bucket_not_found");
  const tooLarge = await request("POST", "/videos", {
    status: 400,
    json: { bucketId: "small", fileId: "too-big" },
  });
  assert.equal(tooLarge.data.type, "storage_invalid_file_size");
  const badId = await request("POST", "/videos", {
    status: 400,
    json: { bucketId: "source", fileId: "bad id" },
  });
  assert.equal(badId.data.type, "general_argument_invalid");
  passed("create_video_validation");

  const rendition = await request("POST", `/videos/${video.$id}/renditions`, {
    status: 202,
    json: { profileId: "profile-h264", output: "hls" },
  });
  assert.equal(rendition.data.status, "pending");
  assert.equal(rendition.data.output, "hls");
  assert.equal(rendition.data.codec, "h264");
  assert.equal(rendition.data.name, "640X360@954");
  assert.equal(rendition.data.progress, "0");
  passed("create_rendition_queued_state");

  const duplicate = await request("POST", `/videos/${video.$id}/renditions`, {
    status: 409,
    json: { profileId: "profile-h264", output: "hls" },
  });
  assert.equal(duplicate.data.type, "video_rendition_already_exists");
  const disabledCodec = await request("POST", `/videos/${video.$id}/renditions`, {
    status: 400,
    json: { profileId: "profile-hevc", output: "hls" },
  });
  assert.equal(disabledCodec.data.type, "video_codec_disabled");
  const badOutput = await request("POST", `/videos/${video.$id}/renditions`, {
    status: 400,
    json: { profileId: "profile-h264", output: "mp4" },
  });
  assert.equal(badOutput.data.type, "general_argument_invalid");
  const missingProfile = await request("POST", `/videos/${video.$id}/renditions`, {
    status: 404,
    json: { profileId: "missing-profile", output: "hls" },
  });
  assert.equal(missingProfile.data.type, "video_profile_not_found");
  passed("rendition_validation");

  const gotRendition = await request("GET", `/videos/${video.$id}/renditions/${rendition.data.$id}`);
  assert.equal(gotRendition.data.status, "pending");
  const renditionList = await request("GET", `/videos/${video.$id}/renditions`);
  assert.equal(renditionList.data.total, 1);
  assert.equal(renditionList.data.renditions[0].$id, rendition.data.$id);
  const pendingStream = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/renditions/${rendition.data.$id}/streams/0/playlist.m3u8`,
    { status: 404 },
  );
  assert.equal(pendingStream.data.type, "video_rendition_not_found");
  passed("rendition_reads_and_pending_playback_gate");

  const segmentBytes = Buffer.from("segment-bytes");
  const initBytes = Buffer.from("init-segment");
  await run(
    "UPDATE platform_video_renditions SET status='ready', target_duration='4', metadata=?, " +
      "response=json_set(response, '$.status', 'ready', '$.progress', '100', '$.targetDuration', '4') " +
      "WHERE project_id=? AND video_id=? AND id=?",
    [
      JSON.stringify({
        hls: [{ id: 0, type: "video", bandwidth: 954000, resolution: "640x360", codecs: "avc1.4d401e" }],
      }),
      project,
      video.$id,
      rendition.data.$id,
    ],
  );
  const segmentPath = `${video.$id}/outputs/hls/renditions/${rendition.data.$id}/segments/`;
  await run(
    "INSERT INTO platform_video_rendition_segments (project_id, id, sequence, rendition_id, stream_id, " +
      "is_init, file_name, path, duration, response) VALUES (?, ?, 1, ?, 0, 1, 'init.mp4', ?, '', ?)",
    [
      project,
      "init-1",
      rendition.data.$id,
      segmentPath,
      JSON.stringify({ $id: "init-1", streamId: 0, isInit: 1, duration: "" }),
    ],
  );
  await run(
    "INSERT INTO platform_video_rendition_segments (project_id, id, sequence, rendition_id, stream_id, " +
      "is_init, file_name, path, duration, response) VALUES (?, ?, 2, ?, 0, 0, 'seg-1.ts', ?, '4.0', ?)",
    [
      project,
      "seg-1",
      rendition.data.$id,
      segmentPath,
      JSON.stringify({ $id: "seg-1", streamId: 0, isInit: 0, duration: "4.0" }),
    ],
  );
  await putArtifact(`${segmentPath}init.mp4`, initBytes, "video/mp4");
  await putArtifact(`${segmentPath}seg-1.ts`, segmentBytes, "video/mp2t");

  const hlsMaster = "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-IMPORTED:YES\n";
  await putArtifact(`${video.$id}/outputs/hls/master.m3u8`, Buffer.from(hlsMaster), "application/x-mpegurl");
  const servedMaster = await request("GET", `/videos/${video.$id}/outputs/hls/master.m3u8`);
  assert.equal(servedMaster.text, hlsMaster);
  assert.equal(servedMaster.response.headers.get("content-type"), "application/x-mpegurl");
  passed("imported_hls_master_is_served");

  const dashMaster = '<?xml version="1.0" encoding="utf-8"?><MPD type="static"></MPD>';
  await putArtifact(`${video.$id}/outputs/dash/master.mpd`, Buffer.from(dashMaster), "application/dash+xml");
  const servedDash = await request("GET", `/videos/${video.$id}/outputs/dash/master.mpd`);
  assert.equal(servedDash.text, dashMaster);
  assert.equal(servedDash.response.headers.get("content-type"), "application/dash+xml");
  passed("imported_dash_master_is_served");

  const playlist = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/renditions/${rendition.data.$id}/streams/0/playlist.m3u8`,
  );
  assert.match(playlist.text, /#EXT-X-MAP:URI=".*project=videos-proof"/);
  assert.match(playlist.text, /#EXTINF:4.0,/);
  assert.match(playlist.text, /seg-1\?project=videos-proof/);
  passed("generated_hls_media_playlist");

  const segment = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/renditions/${rendition.data.$id}/segments/seg-1`,
  );
  assert.equal(segment.response.headers.get("content-type"), "video/mp2t");
  assert.equal(segment.text, segmentBytes.toString());
  const ranged = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/renditions/${rendition.data.$id}/segments/seg-1`,
    { headers: { range: "bytes=0-3" }, status: 206 },
  );
  assert.equal(ranged.response.headers.get("content-range"), `bytes 0-3/${segmentBytes.length}`);
  assert.equal(ranged.text, "segm");
  const unsatisfiable = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/renditions/${rendition.data.$id}/segments/seg-1`,
    { headers: { range: "bytes=999-" }, status: 416 },
  );
  assert.equal(unsatisfiable.response.headers.get("content-range"), `bytes */${segmentBytes.length}`);
  const wrongOutput = await request(
    "GET",
    `/videos/${video.$id}/outputs/dash/renditions/${rendition.data.$id}/segments/seg-1`,
    { status: 404 },
  );
  assert.equal(wrongOutput.data.type, "video_rendition_not_found");
  passed("segment_content_type_and_ranges");

  const playMaster = await request("GET", `/videos/${video.$id}/outputs/hls/master.m3u8`, { apiKey: playKey });
  assert.equal(playMaster.text, hlsMaster);
  passed("play_scope_reaches_imported_manifest");

  const caption = await request("POST", `/videos/${video.$id}/captions`, {
    status: 201,
    json: { bucketId: "source", fileId: "captions", name: "English", code: "eng", default: true },
  });
  assert.equal(caption.data.status, "pending");
  assert.equal(caption.data.default, true);
  assert.equal(caption.data.embedded, false);
  const secondCaption = await request("POST", `/videos/${video.$id}/captions`, {
    status: 201,
    json: { bucketId: "source", fileId: "captions", name: "Francais", code: "fra", default: false },
  });
  assert.equal(secondCaption.data.default, false);
  const invalidLanguage = await request("POST", `/videos/${video.$id}/captions`, {
    status: 400,
    json: { bucketId: "source", fileId: "captions", name: "Bad", code: "zzz" },
  });
  assert.equal(invalidLanguage.data.type, "video_language_code_not_valid");
  const invalidCaptionMime = await request("POST", `/videos/${video.$id}/captions`, {
    status: 400,
    json: { bucketId: "source", fileId: "clip", name: "Bad", code: "eng" },
  });
  assert.equal(invalidCaptionMime.data.type, "video_caption_not_valid");
  passed("caption_create_and_validation");

  const promoted = await request("PATCH", `/videos/${video.$id}/captions/${secondCaption.data.$id}`, {
    json: { name: "French", code: "fra", default: true },
  });
  assert.equal(promoted.data.name, "French");
  assert.equal(promoted.data.default, true);
  const demoted = await request("GET", `/videos/${video.$id}/captions`);
  const original = demoted.data.captions.find((item) => item.$id === caption.data.$id);
  assert.equal(original.default, false);
  const captionPage = await request(
    "GET",
    `/videos/${video.$id}/captions?${query("limit", undefined, [1])}&${query("cursorAfter", undefined, [caption.data.$id])}`,
  );
  assert.equal(captionPage.data.total, 2);
  assert.equal(captionPage.data.captions.length, 1);
  assert.equal(captionPage.data.captions[0].$id, secondCaption.data.$id);
  const deletedCaption = await request("DELETE", `/videos/${video.$id}/captions/${secondCaption.data.$id}`, {
    status: 204,
  });
  assert.equal(deletedCaption.text, "");
  passed("caption_update_default_and_delete");

  const captionBytes = Buffer.from("WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nHello\n");
  const captionPath = `${video.$id}/captions/caption.vtt`;
  await run(
    "UPDATE platform_video_captions SET status='ready', path=?, target_duration='4', size=?, file_id='captions', " +
      "response=json_set(response, '$.status', 'ready', '$.targetDuration', '4') " +
      "WHERE project_id=? AND video_id=? AND id=?",
    [captionPath, captionBytes.length, project, video.$id, caption.data.$id],
  );
  await putArtifact(captionPath, captionBytes, "text/vtt");
  const captionManifest = await request(
    "GET",
    `/videos/${video.$id}/outputs/dash/captions/${caption.data.$id}/manifest`,
  );
  assert.equal(captionManifest.response.headers.get("content-type"), "text/vtt");
  assert.equal(captionManifest.text, captionBytes.toString());
  const etag = captionManifest.response.headers.get("etag");
  assert.ok(etag);
  const notModified = await request(
    "GET",
    `/videos/${video.$id}/outputs/dash/captions/${caption.data.$id}/manifest`,
    { headers: { "if-none-match": etag }, status: 304 },
  );
  assert.equal(notModified.text, "");
  passed("caption_vtt_and_etag");

  const captionSegmentPath = `${video.$id}/outputs/hls/captions/${caption.data.$id}/segments/`;
  const captionSegmentBytes = Buffer.from("WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nHello\n");
  await run(
    "INSERT INTO platform_video_caption_segments (project_id, id, sequence, caption_id, file_name, path, duration, response) " +
      "VALUES (?, 'caption-seg-1', 1, ?, 'seg-1.vtt', ?, '4.0', ?)",
    [
      project,
      caption.data.$id,
      captionSegmentPath,
      JSON.stringify({ $id: "caption-seg-1", duration: "4.0" }),
    ],
  );
  await putArtifact(`${captionSegmentPath}seg-1.vtt`, captionSegmentBytes, "text/vtt");
  const captionSegment = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/captions/${caption.data.$id}/segments/caption-seg-1`,
  );
  assert.equal(captionSegment.response.headers.get("content-type"), "text/vtt");
  assert.equal(captionSegment.text, captionSegmentBytes.toString());
  const captionPlaylist = await request(
    "GET",
    `/videos/${video.$id}/outputs/hls/captions/${caption.data.$id}/manifest`,
  );
  assert.equal(captionPlaylist.response.headers.get("content-type"), "application/x-mpegurl");
  assert.match(captionPlaylist.text, /#EXTM3U/);
  assert.match(captionPlaylist.text, /caption-seg-1\?project=videos-proof/);
  passed("caption_segment_and_hls_manifest");

  const timelinePath = `${video.$id}/timeline/timeline.vtt`;
  const thumbnailPath = `${video.$id}/timeline/thumb-1.jpg`;
  const thumbnailBytes = Buffer.from("jpegdata");
  const timelineBytes = Buffer.from("WEBVTT\n\n00:00:00.000 --> 00:00:00.100\npreviews/thumb-1.jpg\n");
  await run(
    "INSERT INTO platform_video_timelines (project_id, id, sequence, video_id, name, path, size, response) " +
      "VALUES (?, 'thumb-1', 1, ?, 'thumb-1.jpg', ?, ?, ?)",
    [
      project,
      video.$id,
      thumbnailPath,
      thumbnailBytes.length,
      JSON.stringify({ $id: "thumb-1", name: "thumb-1.jpg", path: thumbnailPath, size: thumbnailBytes.length }),
    ],
  );
  await run(
    "INSERT INTO platform_video_timelines (project_id, id, sequence, video_id, name, path, size, response) " +
      "VALUES (?, 'timeline-cues', 2, ?, 'timeline.vtt', ?, ?, ?)",
    [
      project,
      video.$id,
      timelinePath,
      timelineBytes.length,
      JSON.stringify({ $id: "timeline-cues", name: "timeline.vtt", path: timelinePath, size: timelineBytes.length }),
    ],
  );
  await putArtifact(timelinePath, timelineBytes, "text/vtt");
  await putArtifact(thumbnailPath, thumbnailBytes, "image/jpeg");
  const timeline = await request("GET", `/videos/${video.$id}/timelines`);
  assert.equal(timeline.response.headers.get("content-type"), "text/vtt");
  assert.match(timeline.text, /previews\/thumb-1\.jpg\?project=videos-proof/);
  const thumbnail = await request("GET", `/videos/${video.$id}/thumbnails/thumb-1`);
  assert.equal(thumbnail.response.headers.get("content-type"), "image/jpeg");
  assert.equal(thumbnail.text, thumbnailBytes.toString());
  const thumbnailRange = await request("GET", `/videos/${video.$id}/thumbnails/thumb-1`, {
    headers: { range: "bytes=1-3" },
    status: 206,
  });
  assert.equal(thumbnailRange.text, "peg");
  const resizeUnsupported = await request("GET", `/videos/${video.$id}/thumbnails/thumb-1?width=100`, {
    status: 501,
  });
  assert.equal(resizeUnsupported.data.type, "general_service_unsupported");
  const cueAsThumbnail = await request("GET", `/videos/${video.$id}/thumbnails/timeline-cues`, { status: 404 });
  assert.equal(cueAsThumbnail.data.type, "video_thumbnail_not_found");
  passed("timeline_and_thumbnail_artifacts");

  const pendingRendition = await request("POST", `/videos/${second.data.$id}/renditions`, {
    status: 202,
    json: { profileId: "profile-h264", output: "dash" },
  });
  const deletedRendition = await request(
    "DELETE",
    `/videos/${second.data.$id}/renditions/${pendingRendition.data.$id}`,
    { status: 204 },
  );
  assert.equal(deletedRendition.text, "");
  const missingRendition = await request(
    "GET",
    `/videos/${second.data.$id}/renditions/${pendingRendition.data.$id}`,
    { status: 404 },
  );
  assert.equal(missingRendition.data.type, "video_rendition_not_found");
  const startedRendition = await request("POST", `/videos/${second.data.$id}/renditions`, {
    status: 202,
    json: { profileId: "profile-h264", output: "hls" },
  });
  await run(
    "UPDATE platform_video_renditions SET status='started', " +
      "response=json_set(response, '$.status', 'started'), updated_at_ms=? WHERE project_id=? AND id=?",
    [Date.now(), project, startedRendition.data.$id],
  );
  const inProgressRendition = await request(
    "DELETE",
    `/videos/${second.data.$id}/renditions/${startedRendition.data.$id}`,
    { status: 409 },
  );
  assert.equal(inProgressRendition.data.type, "video_rendition_in_progress");
  await run(
    "UPDATE platform_video_renditions SET updated_at_ms=? WHERE project_id=? AND id=?",
    [Date.now() - 43_200_000 - 1_000, project, startedRendition.data.$id],
  );
  await request("DELETE", `/videos/${second.data.$id}/renditions/${startedRendition.data.$id}`, { status: 204 });
  passed("rendition_delete_lifecycle");

  await run(
    "UPDATE platform_video_renditions SET status='started', updated_at_ms=? WHERE project_id=? AND video_id=? AND id=?",
    [Date.now(), project, video.$id, rendition.data.$id],
  );
  const videoInProgress = await request("DELETE", `/videos/${video.$id}`, { status: 409 });
  assert.equal(videoInProgress.data.type, "video_rendition_in_progress");
  await run(
    "UPDATE platform_video_renditions SET updated_at_ms=? WHERE project_id=? AND video_id=? AND id=?",
    [Date.now() - 43_200_000 - 1_000, project, video.$id, rendition.data.$id],
  );
  await run(
    "UPDATE platform_videos SET timeline_status='started', " +
      "response=json_set(response, '$.timelineStatus', 'started'), updated_at_ms=? WHERE project_id=? AND id=?",
    [Date.now(), project, video.$id],
  );
  const timelineInProgress = await request("DELETE", `/videos/${video.$id}`, { status: 409 });
  assert.equal(timelineInProgress.data.type, "video_timeline_in_progress");
  await run(
    "UPDATE platform_videos SET timeline_status='pending', " +
      "response=json_set(response, '$.timelineStatus', 'pending'), updated_at_ms=? WHERE project_id=? AND id=?",
    [Date.now(), project, video.$id],
  );
  passed("video_delete_conflict");

  await run("UPDATE platform_video_captions SET status='started', updated_at_ms=? WHERE project_id=? AND id=?", [
    Date.now(),
    project,
    caption.data.$id,
  ]);
  const captionInProgress = await request("DELETE", `/videos/${video.$id}/captions/${caption.data.$id}`, {
    status: 409,
  });
  assert.equal(captionInProgress.data.type, "video_caption_in_progress");
  await run("UPDATE platform_video_captions SET updated_at_ms=? WHERE project_id=? AND id=?", [
    Date.now() - 43_200_000 - 1_000,
    project,
    caption.data.$id,
  ]);
  await request("DELETE", `/videos/${video.$id}/captions/${caption.data.$id}`, { status: 204 });
  passed("caption_delete_conflict");

  const codecs = await request("GET", "/videos/codecs");
  assert.equal(codecs.data.total, 1);
  assert.equal(codecs.data.codecs[0].$id, "h264");
  assert.deepEqual(codecs.data.codecs[0].outputs, ["hls", "dash", "cmaf"]);
  passed("list_codecs");

  const deletedVideo = await request("DELETE", `/videos/${video.$id}`, { status: 204 });
  assert.equal(deletedVideo.text, "");
  const gone = await request("GET", `/videos/${video.$id}`, { status: 404 });
  assert.equal(gone.data.type, "video_not_found");
  const remainingRenditions = await first(
    "SELECT count(*) AS total FROM platform_video_renditions WHERE project_id=? AND video_id=?",
    [project, video.$id],
  );
  const remainingCaptions = await first(
    "SELECT count(*) AS total FROM platform_video_captions WHERE project_id=? AND video_id=?",
    [project, video.$id],
  );
  const remainingSegments = await first(
    "SELECT count(*) AS total FROM platform_video_rendition_segments WHERE project_id=? AND rendition_id=?",
    [project, rendition.data.$id],
  );
  assert.equal(Number(remainingRenditions.total), 0);
  assert.equal(Number(remainingCaptions.total), 0);
  assert.equal(Number(remainingSegments.total), 0);
  const deleteAgain = await request("DELETE", `/videos/${video.$id}`, { status: 404 });
  assert.equal(deleteAgain.data.type, "video_not_found");
  await request("DELETE", `/videos/${second.data.$id}`, { status: 204 });
  passed("delete_video_cascade");

  console.log(
    JSON.stringify({
      suite: "videos-api-proof",
      scope: "candidate",
      status: "passed",
      scenarios,
    }),
  );
} catch (error) {
  console.error(
    JSON.stringify({
      suite: "videos-api-proof",
      scope: "candidate",
      status: "failed",
      scenarios,
      error: error instanceof Error ? error.stack : String(error),
    }),
  );
  process.exitCode = 1;
} finally {
  await runtime.dispose();
}
