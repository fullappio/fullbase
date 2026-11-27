use serde_json::json;
use worker::{Env, Request, Response, Result, d1::D1Database};

use super::team_access;
use crate::{
    access::Denial,
    project::{Grant, keys, model::Format},
    session::SessionUser,
};

pub(super) const READ: &[&str] = &["organization.projects.keys.read", "keys.read"];
pub(super) const WRITE: &[&str] = &["organization.projects.keys.write", "keys.write"];

const OWNED: &str = "
    p.id<>'console' AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
    AND t.id=?3 AND t.id=json_extract(p.project_metadata,'$.teamId')
    AND CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT)=CAST(t.source_sequence AS TEXT)
";

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    team: &str,
    project: &str,
    action: keys::Route<'_>,
    format: Format,
) -> Result<Response> {
    let Some(membership) = team_access(db, user, team).await? else {
        return super::team_missing();
    };
    if membership.member == 0 {
        return Denial::Unauthorized.response();
    }
    if membership.writer == 0 {
        // The reference names the member's email; its role label comes from
        // the membership role, which is empty for a role outside
        // app/config/roles.php (reported, not copied).
        return Denial::ScopeActor { names: WRITE, role: "users", actor: crate::access::session_actor(user) }
            .response();
    }
    let owned = db
        .prepare(format!(
            "SELECT 1 AS owned FROM platform_projects p
             JOIN platform_teams t ON t.project_id='console' AND t.id=?3
             WHERE p.id=?1 AND {OWNED}"
        ))
        .bind_refs([project, &user.user_id, team].map(worker::d1::D1Type::Text).iter())?
        .first::<u8>(Some("owned"))
        .await?
        .is_some();
    if !owned {
        return Denial::ProjectNotFound.response();
    }
    let read = matches!(action, keys::Route::List | keys::Route::Get(_));
    let names: &'static [&'static str] = if read { READ } else { WRITE };
    let proof = json!({"user": user.user_id, "session": user.session_id, "digest": user.digest}).to_string();
    let scope = if read { crate::access::Scope::KeysRead } else { crate::access::Scope::KeysWrite };
    let grant = Grant {
        project,
        proof: &proof,
        actor: &user.user_id,
        scope,
        has_jwt: false,
        names: Some(names),
        trusted: super::is_organization_key(user),
    };
    action.respond(request, env, db, &grant, format).await
}
