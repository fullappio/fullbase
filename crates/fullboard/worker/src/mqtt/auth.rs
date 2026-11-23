use serde::{Deserialize, Serialize};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access,
    databases::valid_id,
    origin::variable,
    session::{self, SessionUser},
};

use super::packet::Auth;

const NOW: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Identity {
    pub(super) project: String,
    pub(super) user: String,
    session: String,
    digest: String,
    expires: Option<u64>,
    pub(super) method: String,
}

impl Identity {
    pub(super) async fn authenticate(env: &Env, db: &D1Database, auth: &Auth<'_>) -> Result<Option<Self>> {
        let project = if auth.project.is_empty() { "console" } else { auth.project };
        let Ok(token) = std::str::from_utf8(auth.credential) else { return Ok(None) };
        if token.is_empty() || !valid_id(project) {
            return Ok(None);
        }
        let user: Option<SessionUser> = match auth.method {
            "appwrite-session" => session::resolve_encoded(token, db, project).await?,
            "appwrite-jwt" => access::resolve_jwt(env, db, project, token).await?.ok().flatten().map(|(user, _)| user),
            _ => None,
        };
        let Some(user) = user.filter(|user| {
            user.enabled == 1 && (!user.has_session() || user.factors >= u32::from(user.minimum_factors))
        }) else {
            return Ok(None);
        };
        Ok(Some(Self {
            project: project.to_owned(),
            user: user.user_id,
            session: user.session_id,
            digest: user.digest,
            expires: user.jwt_expires_at_ms,
            method: auth.method.to_owned(),
        }))
    }

    pub(super) async fn active(&self, db: &D1Database) -> Result<bool> {
        if self.expires.is_some_and(|expiry| expiry <= Date::now().as_millis()) {
            return Ok(false);
        }
        let result = db
            .prepare(format!(
                "SELECT 1 AS active FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
             WHERE (u.project_id,u.id)=(?1,?2) AND u.enabled=1
               AND (?3='' OR EXISTS (
                 SELECT 1 FROM platform_sessions s WHERE (s.project_id,s.user_id,s.id,s.secret_digest)=(?1,?2,?3,?4)
                   AND s.expires_at_ms>={NOW} AND s.factors>=u.minimum_factors
                   AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>p.sessions_invalidated_at_ms)
               ))"
            ))
            .bind_refs([self.project.as_str(), &self.user, &self.session, &self.digest].map(D1Type::Text).iter())?
            .first::<i32>(Some("active"))
            .await?;
        Ok(result.is_some())
    }

    pub(super) async fn limit(&self, env: &Env, db: &D1Database, action: &str, maximum: i32) -> Result<bool> {
        if variable(env, "_APP_OPTIONS_ABUSE").is_some_and(|value| value != "enabled") {
            return Ok(true);
        }
        Ok(db
            .prepare(
                "INSERT INTO platform_mqtt_rates(project_id,user_id,action,minute,events)
             VALUES(?1,?2,?3,unixepoch()/60,1) ON CONFLICT(project_id,user_id,action,minute)
             DO UPDATE SET events=events+1 WHERE events<?4 RETURNING events",
            )
            .bind_refs(
                [D1Type::Text(&self.project), D1Type::Text(&self.user), D1Type::Text(action), D1Type::Integer(maximum)]
                    .iter(),
            )?
            .first::<i32>(Some("events"))
            .await?
            .is_some())
    }

    pub(super) async fn admit(&self, env: &Env, db: &D1Database, id: &str, client: &str, clean: bool) -> Result<bool> {
        let limit = variable(env, "_APP_LIMIT_MQTT_CONNECTIONS")
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(32)
            .max(1);
        let args = [D1Type::Text(&self.project), D1Type::Text(&self.user), D1Type::Text(id)];
        let insert = db
            .prepare(format!(
                "INSERT INTO platform_mqtt_connections(project_id,user_id,id,expires_at_ms)
             SELECT ?1,?2,?3,{NOW}+90000
             WHERE (SELECT count(*) FROM platform_mqtt_connections
                    WHERE (project_id,user_id)=(?1,?2) AND expires_at_ms>{NOW})<?4 RETURNING id"
            ))
            .bind_refs(args.iter().chain([&D1Type::Integer(limit)]))?;
        let mut statements = vec![insert];
        if clean {
            statements.push(
                db.prepare(
                    "DELETE FROM platform_mqtt_cursors WHERE (project_id,user_id,client_id)=(?1,?2,?4)
                 AND ?3 IS NOT NULL AND changes()=1",
                )
                .bind_refs(args.iter().chain([&D1Type::Text(client)]))?,
            );
        }
        Ok(!db.batch(statements).await?[0].results::<serde_json::Value>()?.is_empty())
    }
}

pub(super) async fn refresh(db: &D1Database, id: &str) -> Result<bool> {
    Ok(db
        .prepare(format!("UPDATE platform_mqtt_connections SET expires_at_ms={NOW}+90000 WHERE id=?1 RETURNING id"))
        .bind_refs([&D1Type::Text(id)])?
        .first::<String>(Some("id"))
        .await?
        .is_some())
}

pub(super) async fn release(db: &D1Database, id: &str) -> Result<()> {
    db.prepare("DELETE FROM platform_mqtt_connections WHERE id=?1").bind_refs([&D1Type::Text(id)])?.run().await?;
    Ok(())
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    db.batch(vec![
        db.prepare(format!("DELETE FROM platform_mqtt_connections WHERE expires_at_ms<{NOW}")),
        db.prepare("DELETE FROM platform_mqtt_rates WHERE minute<unixepoch()/60-2"),
        db.prepare(format!("DELETE FROM platform_mqtt_cursors WHERE touched_at_ms<{NOW}-604800000")),
    ])
    .await?;
    Ok(())
}
