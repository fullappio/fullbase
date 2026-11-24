pub fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && !value.chars().any(|character| character.is_control() || matches!(character, '/' | '\\'))
}

/// A publishable asset path: one or more safe components joined by `/`.
///
/// The root itself is represented by an empty path, so it is not a valid asset
/// path. Callers that serve the root handle that case before mounting an asset.
pub fn valid_path(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('/') && value.split('/').all(valid_component)
}

pub fn withheld(path: &str) -> bool {
    path.split('/').any(|part| part.starts_with(".env"))
        || matches!(
            path.split('/').next(),
            Some("__opr" | ".extracted" | "code.tar" | "code.tar.gz" | "code.sqfs" | "code.gz")
        )
}

pub fn object_key(project: &str, site: &str, deployment: &str, asset_set: &str, path: &str) -> String {
    format!("site-deployments/{project}/{site}/{deployment}/{asset_set}/{path}")
}
