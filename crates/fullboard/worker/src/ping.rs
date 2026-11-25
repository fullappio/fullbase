//! The reference's `GET /v1/ping` connectivity probe.
//!
//! The action lives in `app/controllers/general.php` rather than a platform
//! module, so it has no `Route::lookup` table and needs its own arm in
//! `dispatch_rest`. `app/config/roles.php` grants the `global` scope to guests,
//! users and keys alike; `Scope::Public` is this worker's equivalent gate.
//!
//! The first ping is the only one that stores the counter and timestamp and
//! emits `projects.<id>.ping`; every call answers the plain-text `Pong!` body.
//! The GraphQL resolver has the same behaviour for `pingGet`, because the
//! reference route is absent from the module metadata GraphQL replays through.

use worker::{Date, Env, Method, Request, Response, Result, d1::D1Type};

use crate::{
    access::{self, Access, Scope},
    http,
};

pub fn matches(request: &Request) -> bool {
    request.method() == Method::Get && request.path() == "/v1/ping"
}

pub async fn respond(request: &Request, env: &Env) -> Result<Response> {
    let project = match access::require(request, env, Scope::Public).await? {
        Access::Granted { project, .. } => project,
        Access::Denied(denial) => return denial.response(),
    };
    if project == "console" {
        return project_not_found();
    }
    let db = env.d1("PLATFORM")?;
    let count = db
        .prepare(
            "SELECT coalesce(json_extract(project_metadata,'$.pingCount'),0) AS count
             FROM platform_projects WHERE id=?1",
        )
        .bind_refs([&D1Type::Text(&project)].into_iter())?
        .first::<i64>(Some("count"))
        .await?;
    let Some(count) = count else { return project_not_found() };
    if count == 0 {
        let stamp = crate::account::iso(Date::now().as_millis() as i64)?;
        let event = format!("projects.{project}.ping");
        let resource = format!("project/{project}");
        db.batch(vec![
            db.prepare(
                "UPDATE platform_projects
                 SET project_metadata=json_set(project_metadata,'$.pingCount',1,'$.pingedAt',?2)
                 WHERE id=?1",
            )
            .bind_refs([&D1Type::Text(&project), &D1Type::Text(&stamp)].into_iter())?,
            db.prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,'',?2,'',?3,
                        json_object('$id',id,'name',coalesce(display_name,''),'pingCount',1,'pingedAt',?4),?4
                 FROM platform_projects WHERE id=?1",
            )
            .bind_refs(
                [
                    &D1Type::Text(&project),
                    &D1Type::Text(&event),
                    &D1Type::Text(&resource),
                    &D1Type::Text(&stamp),
                ]
                .into_iter(),
            )?,
        ])
        .await?;
    }
    pong()
}

fn project_not_found() -> Result<Response> {
    http::error(
        404,
        "project_not_found",
        "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.",
    )
}

fn pong() -> Result<Response> {
    let mut response = Response::from_body(worker::ResponseBody::Body(b"Pong!".to_vec()))?;
    response.headers_mut().set("Content-Type", "text/plain; charset=utf-8")?;
    Ok(response)
}