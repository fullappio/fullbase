//! Project-namespaced R2 object keys.
//!
//! Every object this worker creates names its project before the family, so two
//! projects that hold the same resource ID can never resolve to the same
//! object: `{project}/{family}/{...}`. The project segment is not a secret and
//! never replaces the D1 lookup; it makes a leaked key non-transferable across
//! tenants.
//!
//! Objects written before the prefix keep their old shape; the avatar family
//! rebuilds that shape at its call site so reads and deletes can still reach
//! them. `media` keeps the video layout the media pipeline has always written.

/// Builds `{project}/{family}/{rest...}` for a new object.
///
/// `None` when a segment is empty, `.`, `..`, contains `/`, or carries a
/// control character, so a malformed identifier cannot escape its family or
/// project prefix.
pub(crate) fn object(project: &str, family: &str, rest: &[&str]) -> Option<String> {
    assemble([project, family].into_iter().chain(rest.iter().copied()))
}

/// `videos/{project}/{path}`: the layout the media pipeline writes.
///
/// Video artifacts are produced outside the worker, so the family stays first,
/// but the project segment is still required and validated.
pub(crate) fn media(project: &str, path: &str) -> Option<String> {
    assemble(["videos", project].into_iter().chain(path.split('/')))
}

fn assemble<'a>(segments: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut key = String::new();
    for segment in segments {
        if segment.is_empty()
            || matches!(segment, "." | "..")
            || segment.contains('/')
            || segment.bytes().any(|byte| byte < 32 || byte == 127)
        {
            return None;
        }
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(segment);
    }
    Some(key)
}
