pub fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && !value.chars().any(|character| character.is_control() || matches!(character, '/' | '\\'))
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
