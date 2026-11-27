mod api;
mod data;
mod model;
mod playback;
mod query;
mod storage;

use worker::{Env, Method, Request, Response, Result};

use self::model::Actor;
use crate::{
    access::{self, Access, Denial, Scope},
    http, permissions,
};

pub fn matches(path: &str) -> bool {
    path == "/v1/videos" || path.starts_with("/v1/videos/")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let Some(route) = Route::lookup(request.method(), &path) else {
        return http::route_not_found();
    };
    let actor = match authenticate(request, env, route.scope()).await? {
        Ok(actor) => actor,
        Err(denial) => return denial.response(),
    };
    route.respond(request, env, &actor).await
}

#[derive(Clone, Copy)]
enum VideoScope {
    Read,
    Write,
    Play,
}

impl VideoScope {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Read => &["videos.read"],
            Self::Write => &["videos.write"],
            // Playback URLs are handed straight to a player. Guests hold
            // `videos.play`; members and API keys may hold `videos.read`.
            Self::Play => &["videos.play", "videos.read"],
        }
    }
}

async fn authenticate(request: &Request, env: &Env, scope: VideoScope) -> Result<std::result::Result<Actor, Denial>> {
    let project = access::request_project(request)?;
    let (project, session, key) = match access::require_project(request, env, Scope::Public, &project).await? {
        Access::Granted { project, session, key_digest } => (project, session, key_digest),
        Access::Denied(denial) => return Ok(Err(denial)),
    };
    let names = scope.names();
    let permitted = match (&key, &session) {
        (Some(digest), _) => access::key_scopes(&env.d1("PLATFORM")?, &project, digest)
            .await?
            .is_some_and(|scopes| scopes.iter().any(|name| names.contains(&name.as_str()))),
        (None, Some(_)) => true,
        (None, None) => names.contains(&"videos.play"),
    };
    if !permitted {
        if key.is_some() {
            return Ok(Err(Denial::key_scope(request, &project, names)));
        }
        let role = if session.is_some() { "users" } else { "guests" };
        return Ok(Err(Denial::Scope { names, role }));
    }
    let roles = permissions::caller_roles(session.as_ref())?;
    Ok(Ok(Actor { project, session, key, roles }))
}

enum Route<'a> {
    List,
    Create,
    Codecs,
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
    ListRenditions(&'a str),
    CreateRendition(&'a str),
    GetRendition(&'a str, &'a str),
    DeleteRendition(&'a str, &'a str),
    ListCaptions(&'a str),
    CreateCaption(&'a str),
    UpdateCaption(&'a str, &'a str),
    DeleteCaption(&'a str, &'a str),
    Timeline(&'a str),
    Thumbnail(&'a str, &'a str),
    Master(&'a str, &'a str, &'a str),
    StreamPlaylist(&'a str, &'a str, &'a str, &'a str),
    Segment(&'a str, &'a str, &'a str, &'a str),
    CaptionManifest(&'a str, &'a str, &'a str),
    CaptionSegment(&'a str, &'a str, &'a str, &'a str),
}

impl<'a> Route<'a> {
    fn lookup(method: Method, path: &'a str) -> Option<Self> {
        if path == "/v1/videos" {
            return match method {
                Method::Get => Some(Self::List),
                Method::Post => Some(Self::Create),
                _ => None,
            };
        }
        if path == "/v1/videos/codecs" {
            return (method == Method::Get).then_some(Self::Codecs);
        }
        let rest = path.strip_prefix("/v1/videos/")?;
        let parts = rest.split('/').collect::<Vec<_>>();
        if parts.iter().any(|part| part.is_empty()) {
            return None;
        }
        match (method, parts.as_slice()) {
            (Method::Get, [video]) => Some(Self::Get(video)),
            (Method::Put, [video]) => Some(Self::Update(video)),
            (Method::Delete, [video]) => Some(Self::Delete(video)),
            (Method::Get, [video, "renditions"]) => Some(Self::ListRenditions(video)),
            (Method::Post, [video, "renditions"]) => Some(Self::CreateRendition(video)),
            (Method::Get, [video, "renditions", rendition]) => Some(Self::GetRendition(video, rendition)),
            (Method::Delete, [video, "renditions", rendition]) => Some(Self::DeleteRendition(video, rendition)),
            (Method::Get, [video, "captions"]) => Some(Self::ListCaptions(video)),
            (Method::Post, [video, "captions"]) => Some(Self::CreateCaption(video)),
            (Method::Patch, [video, "captions", caption]) => Some(Self::UpdateCaption(video, caption)),
            (Method::Delete, [video, "captions", caption]) => Some(Self::DeleteCaption(video, caption)),
            (Method::Get, [video, "timelines"]) => Some(Self::Timeline(video)),
            (Method::Get, [video, "thumbnails", thumbnail]) => Some(Self::Thumbnail(video, thumbnail)),
            (Method::Get, [video, "outputs", output, "master.m3u8"]) => Some(Self::Master(video, output, "m3u8")),
            (Method::Get, [video, "outputs", output, "master.mpd"]) => Some(Self::Master(video, output, "mpd")),
            (Method::Get, [video, "outputs", output, "renditions", rendition, "streams", stream, "playlist.m3u8"])
                if matches!(*output, "hls" | "cmaf") =>
            {
                Some(Self::StreamPlaylist(video, output, rendition, stream))
            }
            (Method::Get, [video, "outputs", output, "renditions", rendition, "segments", segment]) => {
                Some(Self::Segment(video, output, rendition, segment))
            }
            (Method::Get, [video, "outputs", output, "captions", caption, "manifest"]) => {
                Some(Self::CaptionManifest(video, output, caption))
            }
            (Method::Get, [video, "outputs", output, "captions", caption, "segments", segment]) => {
                Some(Self::CaptionSegment(video, output, caption, segment))
            }
            _ => None,
        }
    }

    fn scope(&self) -> VideoScope {
        match self {
            Self::List
            | Self::Get(_)
            | Self::Codecs
            | Self::ListRenditions(_)
            | Self::GetRendition(..)
            | Self::ListCaptions(_) => VideoScope::Read,
            Self::Create
            | Self::Update(_)
            | Self::Delete(_)
            | Self::CreateRendition(_)
            | Self::DeleteRendition(..)
            | Self::CreateCaption(_)
            | Self::UpdateCaption(..)
            | Self::DeleteCaption(..) => VideoScope::Write,
            Self::Timeline(_)
            | Self::Thumbnail(..)
            | Self::Master(..)
            | Self::StreamPlaylist(..)
            | Self::Segment(..)
            | Self::CaptionManifest(..)
            | Self::CaptionSegment(..) => VideoScope::Play,
        }
    }

    async fn respond(self, request: &mut Request, env: &Env, actor: &Actor) -> Result<Response> {
        match self {
            Self::List => api::list_videos(request, env, actor).await,
            Self::Create => api::create_video(request, env, actor).await,
            Self::Codecs => api::list_codecs(),
            Self::Get(video) => api::get_video(env, actor, video).await,
            Self::Update(video) => api::update_video(request, env, actor, video).await,
            Self::Delete(video) => api::delete_video(env, actor, video).await,
            Self::ListRenditions(video) => api::list_renditions(request, env, actor, video).await,
            Self::CreateRendition(video) => api::create_rendition(request, env, actor, video).await,
            Self::GetRendition(video, rendition) => api::get_rendition(env, actor, video, rendition).await,
            Self::DeleteRendition(video, rendition) => api::delete_rendition(env, actor, video, rendition).await,
            Self::ListCaptions(video) => api::list_captions(request, env, actor, video).await,
            Self::CreateCaption(video) => api::create_caption(request, env, actor, video).await,
            Self::UpdateCaption(video, caption) => api::update_caption(request, env, actor, video, caption).await,
            Self::DeleteCaption(video, caption) => api::delete_caption(env, actor, video, caption).await,
            Self::Timeline(video) => playback::timeline(request, env, actor, video).await,
            Self::Thumbnail(video, thumbnail) => playback::thumbnail(request, env, actor, video, thumbnail).await,
            Self::Master(video, output, extension) => {
                playback::master(request, env, actor, video, output, extension).await
            }
            Self::StreamPlaylist(video, output, rendition, stream) => {
                playback::stream_playlist(request, env, actor, video, output, rendition, stream).await
            }
            Self::Segment(video, output, rendition, segment) => {
                playback::rendition_segment(request, env, actor, video, output, rendition, segment).await
            }
            Self::CaptionManifest(video, output, caption) => {
                playback::caption_manifest(request, env, actor, video, output, caption).await
            }
            Self::CaptionSegment(video, output, caption, segment) => {
                playback::caption_segment(request, env, actor, video, output, caption, segment).await
            }
        }
    }
}
