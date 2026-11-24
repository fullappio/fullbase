-- Videos, renditions, captions and their packaged artifacts.
--
-- Each table is project-scoped. Rows keep the reference document shape in
-- `response` so the HTTP layer can return the same model fields, while the
-- flat columns back filters, ordering, cursors and status guards without
-- parsing JSON for every predicate.
--
-- Artifact bytes are not stored here. Imported manifests, segments,
-- thumbnails and timelines live in the FILES R2 bucket under
-- `videos/{projectId}/...`; the row path is resolved by the worker.

CREATE TABLE platform_video_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    last_sequence INTEGER NOT NULL DEFAULT 0 CHECK (last_sequence >= 0),
    PRIMARY KEY (project_id, kind)
) STRICT;

CREATE TABLE platform_videos (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    bucket_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    format TEXT NOT NULL DEFAULT '',
    duration INTEGER NOT NULL DEFAULT 0 CHECK (duration >= 0),
    width INTEGER NOT NULL DEFAULT 0 CHECK (width >= 0),
    height INTEGER NOT NULL DEFAULT 0 CHECK (height >= 0),
    video_codec TEXT NOT NULL DEFAULT '',
    video_bit_rate INTEGER NOT NULL DEFAULT 0 CHECK (video_bit_rate >= 0),
    audio_codec TEXT NOT NULL DEFAULT '',
    audio_bit_rate INTEGER NOT NULL DEFAULT 0 CHECK (audio_bit_rate >= 0),
    timeline_status TEXT NOT NULL
        CHECK (timeline_status IN ('pending', 'started', 'ready', 'skipped', 'error')),
    search TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, sequence)
) STRICT;

CREATE INDEX platform_videos_order ON platform_videos (project_id, sequence);
CREATE INDEX platform_videos_created ON platform_videos (project_id, created_at_ms);
CREATE INDEX platform_videos_status ON platform_videos (project_id, timeline_status);
CREATE INDEX platform_videos_source ON platform_videos (project_id, bucket_id, file_id);

CREATE TABLE platform_video_renditions (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    video_id TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    output TEXT NOT NULL CHECK (output IN ('hls', 'dash', 'cmaf')),
    codec TEXT NOT NULL DEFAULT 'h264',
    status TEXT NOT NULL
        CHECK (status IN ('pending', 'started', 'ended', 'ready', 'error', 'aborted')),
    name TEXT NOT NULL DEFAULT '',
    width INTEGER NOT NULL DEFAULT 0 CHECK (width >= 0),
    height INTEGER NOT NULL DEFAULT 0 CHECK (height >= 0),
    video_bit_rate INTEGER NOT NULL DEFAULT 0 CHECK (video_bit_rate >= 0),
    audio_bit_rate INTEGER NOT NULL DEFAULT 0 CHECK (audio_bit_rate >= 0),
    progress TEXT NOT NULL DEFAULT '',
    target_duration TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    metadata TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata)),
    started_at TEXT NOT NULL DEFAULT '',
    ended_at TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, video_id, output, profile_id),
    FOREIGN KEY (project_id, video_id) REFERENCES platform_videos (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_video_renditions_order ON platform_video_renditions (project_id, video_id, sequence);
CREATE INDEX platform_video_renditions_status ON platform_video_renditions (project_id, video_id, status);

CREATE TABLE platform_video_rendition_segments (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    rendition_id TEXT NOT NULL,
    stream_id INTEGER NOT NULL DEFAULT 0 CHECK (stream_id >= 0),
    is_init INTEGER NOT NULL DEFAULT 0 CHECK (is_init IN (0, 1)),
    file_name TEXT NOT NULL,
    path TEXT NOT NULL,
    duration TEXT NOT NULL DEFAULT '',
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, rendition_id) REFERENCES platform_video_renditions (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_video_rendition_segments_order
    ON platform_video_rendition_segments (project_id, rendition_id, stream_id, sequence);

CREATE TABLE platform_video_captions (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    video_id TEXT NOT NULL,
    bucket_id TEXT NOT NULL DEFAULT '',
    file_id TEXT NOT NULL DEFAULT '',
    file_object_key TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    code TEXT NOT NULL DEFAULT '',
    default_flag INTEGER NOT NULL DEFAULT 0 CHECK (default_flag IN (0, 1)),
    status TEXT NOT NULL
        CHECK (status IN ('pending', 'started', 'ready', 'error', 'aborted')),
    target_duration TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    path TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, video_id) REFERENCES platform_videos (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_video_captions_order ON platform_video_captions (project_id, video_id, sequence);
CREATE INDEX platform_video_captions_status ON platform_video_captions (project_id, video_id, status);
CREATE INDEX platform_video_captions_default ON platform_video_captions (project_id, video_id, default_flag);

CREATE TABLE platform_video_caption_segments (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    caption_id TEXT NOT NULL,
    file_name TEXT NOT NULL,
    path TEXT NOT NULL,
    duration TEXT NOT NULL DEFAULT '',
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, caption_id) REFERENCES platform_video_captions (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_video_caption_segments_order
    ON platform_video_caption_segments (project_id, caption_id, sequence);

CREATE TABLE platform_video_timelines (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    video_id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    path TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, video_id, name),
    FOREIGN KEY (project_id, video_id) REFERENCES platform_videos (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_video_timelines_order ON platform_video_timelines (project_id, video_id, sequence);

-- Platform events mirror the reference queue messages so realtime, audits and
-- function triggers observe video writes the same way they observe other
-- resources. The API key actor is not stored on video rows and is left empty.
CREATE TRIGGER platform_videos_created AFTER INSERT ON platform_videos
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'videos.' || NEW.id || '.create', 'video.create', 'video/' || NEW.id,
            NEW.response, NEW.created_at);
END;

CREATE TRIGGER platform_videos_updated AFTER UPDATE OF revision ON platform_videos
WHEN NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'videos.' || NEW.id || '.update', 'video.update', 'video/' || NEW.id,
            NEW.response, NEW.updated_at);
END;

CREATE TRIGGER platform_videos_deleted AFTER DELETE ON platform_videos
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '', 'videos.' || OLD.id || '.delete', 'video.delete', 'video/' || OLD.id,
            OLD.response, OLD.updated_at);
END;

CREATE TRIGGER platform_video_renditions_created AFTER INSERT ON platform_video_renditions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '',
            'videos.' || NEW.video_id || '.renditions.' || NEW.id || '.create',
            'rendition.create', 'video/' || NEW.video_id || '/rendition/' || NEW.id,
            NEW.response, NEW.created_at);
END;

CREATE TRIGGER platform_video_renditions_deleted AFTER DELETE ON platform_video_renditions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '',
            'videos.' || OLD.video_id || '.renditions.' || OLD.id || '.delete',
            'rendition.delete', 'video/' || OLD.video_id || '/rendition/' || OLD.id,
            OLD.response, OLD.updated_at);
END;

CREATE TRIGGER platform_video_captions_created AFTER INSERT ON platform_video_captions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '',
            'videos.' || NEW.video_id || '.captions.' || NEW.id || '.create',
            'caption.create', 'video/' || NEW.video_id || '/caption/' || NEW.id,
            NEW.response, NEW.created_at);
END;

CREATE TRIGGER platform_video_captions_updated AFTER UPDATE OF revision ON platform_video_captions
WHEN NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '',
            'videos.' || NEW.video_id || '.captions.' || NEW.id || '.update',
            'caption.update', 'video/' || NEW.video_id || '/caption/' || NEW.id,
            NEW.response, NEW.updated_at);
END;

CREATE TRIGGER platform_video_captions_deleted AFTER DELETE ON platform_video_captions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '',
            'videos.' || OLD.video_id || '.captions.' || OLD.id || '.delete',
            'caption.delete', 'video/' || OLD.video_id || '/caption/' || OLD.id,
            OLD.response, OLD.updated_at);
END;