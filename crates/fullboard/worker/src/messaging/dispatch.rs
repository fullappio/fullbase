mod recipients;

use serde::{Deserialize, Serialize};
use worker::{
    Env, Result,
    d1::{D1Database, D1Type},
};

use crate::events;

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
const STAMP: &str = "strftime('%Y-%m-%dT%H:%M:%f+00:00','now')";

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Wake {
    project_id: String,
    message_id: String,
    message_sequence: String,
}

impl Wake {
    fn args(&self) -> [D1Type<'_>; 3] {
        [&self.project_id, &self.message_id, &self.message_sequence].map(|value| D1Type::Text(value))
    }
}

pub(crate) async fn announce(env: &Env, project: Option<&str>) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let due = format!(
        "SELECT project_id,id AS message_id,CAST(sequence AS TEXT) AS message_sequence
         FROM platform_messaging_messages
         WHERE dispatch_due_at_ms<={NOW_MS} AND status IN ('processing','scheduled')
         {} ORDER BY dispatch_due_at_ms,project_id,id LIMIT 32",
        if project.is_some() { "AND project_id=?1" } else { "" }
    );
    let due = db.prepare(due);
    let due = if let Some(project) = project { due.bind_refs([&D1Type::Text(project)])? } else { due };
    let mut wakes = due.all().await?.results::<Wake>()?;
    if project.is_none() {
        let pending = db
            .prepare(
                "SELECT project_id,message_id,CAST(message_sequence AS TEXT) AS message_sequence
             FROM platform_messaging_delivery_plans WHERE phase NOT IN ('ready','failed')
             ORDER BY touched_at_ms,project_id,message_id LIMIT 32",
            )
            .all()
            .await?
            .results::<Wake>()?;
        wakes.extend(pending);
    }
    events::send_message_plans(env, wakes).await
}

pub(crate) async fn consume(env: &Env, db: &D1Database, wake: &Wake) -> Result<()> {
    claim(db, wake).await?;
    if recipients::advance(db, wake).await? {
        // A failed enqueue leaves the committed cursor available to the next Cron.
        events::send_message_plans(env, vec![wake.clone()]).await?;
    }
    Ok(())
}

async fn claim(db: &D1Database, wake: &Wake) -> Result<()> {
    let args = wake.args();
    let claim = db
        .prepare(format!(
            "INSERT INTO platform_messaging_delivery_plans
                 (project_id,message_id,message_sequence,default_provider_id,default_provider_sequence,default_provider,
                  appwrite_provider_id,appwrite_provider_sequence,touched_at_ms)
             SELECT m.project_id,m.id,m.sequence,p.id,p.sequence,p.provider,a.id,a.sequence,{NOW_MS}
             FROM platform_messaging_messages m
             LEFT JOIN platform_messaging_provider_catalog p ON p.project_id=m.project_id AND p.sequence=(
                SELECT sequence FROM platform_messaging_provider_catalog q
                WHERE q.project_id=m.project_id AND q.channel=m.provider_type AND q.enabled=1 ORDER BY sequence LIMIT 1
             )
             LEFT JOIN platform_messaging_provider_catalog a ON a.project_id=m.project_id AND a.sequence=(
                SELECT sequence FROM platform_messaging_provider_catalog q WHERE q.project_id=m.project_id
                 AND q.provider='appwrite' AND q.channel='push' AND q.enabled=1 AND m.provider_type='push'
                ORDER BY sequence LIMIT 1
             )
             WHERE (m.project_id,m.id,m.sequence)=(?1,?2,CAST(?3 AS INTEGER))
               AND m.dispatch_due_at_ms<={NOW_MS} AND m.status IN ('scheduled','processing')
             ON CONFLICT(project_id,message_id,message_sequence) DO NOTHING"
        ))
        .bind_refs(args.iter())?;
    let transition = db
        .prepare(format!(
            "UPDATE platform_messaging_messages SET status='processing',dispatch_due_at_ms=NULL,
                updated_at={STAMP},revision=revision+1
             WHERE (project_id,id,sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND changes()=1"
        ))
        .bind_refs(args.iter())?;
    db.batch(vec![claim, transition]).await?;
    Ok(())
}
