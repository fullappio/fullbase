use serde::{Deserialize, Serialize};
use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{NOW_MS, STAMP, Wake};

const PAGE: usize = 64;

// The reference walks targets with `Query::orderAsc('$sequence')`, so a page follows the project-wide
// target order across users; the user and target IDs only break ties an import left in the data.
const TARGET_ORDER: &str = "printf('%020d',t.sequence) || ':' || t.user_id || ':' || t.id";

const INSTANCE: &str = "(project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER))";
const CURRENT: &str = "EXISTS (
    SELECT 1 FROM platform_messaging_delivery_plans
     WHERE (project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
       AND revision=CAST(?4 AS INTEGER)
)";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Topics,
    Users,
    Targets,
    Emails,
    Targetless,
    Classify,
    Wakes,
    Ready,
    Failed,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Topics => "topics",
            Self::Users => "users",
            Self::Targets => "targets",
            Self::Emails => "emails",
            Self::Targetless => "targetless",
            Self::Classify => "classify",
            Self::Wakes => "wakes",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Topics => Self::Users,
            Self::Users => Self::Targets,
            Self::Targets => Self::Emails,
            Self::Emails => Self::Targetless,
            Self::Targetless => Self::Classify,
            Self::Classify => Self::Wakes,
            Self::Wakes => Self::Ready,
            terminal => terminal,
        }
    }
}

#[derive(Deserialize)]
struct Plan {
    phase: Phase,
    cursor: String,
    revision: String,
    default_provider_id: Option<String>,
}

#[derive(Deserialize)]
struct Row {
    cursor: String,
    identifier: String,
    user_id: String,
    topic_id: String,
    provider_id: String,
    provider_sequence: String,
    provider: String,
}

#[derive(Serialize)]
struct Recipient<'a> {
    kind: &'static str,
    source: String,
    destination: String,
    provider_id: &'a str,
    provider_sequence: &'a str,
    provider: &'a str,
    user_id: &'a str,
    topic_id: &'a str,
    mode: &'static str,
    key: String,
}

impl Row {
    fn recipient(&self, phase: Phase) -> Result<Recipient<'_>> {
        let source = if self.topic_id.is_empty() { phase.name().to_owned() } else { self.topic_id.clone() };
        let (kind, destination, scope, purpose) = match (self.provider.as_str(), self.topic_id.as_str(), phase) {
            ("appwrite", "", _) => ("mqtt-user", format!("users/{}", self.user_id), "", ""),
            ("appwrite", topic, _) => ("mqtt-topic", topic.to_owned(), "", ""),
            (_, _, Phase::Emails) => ("email", self.identifier.clone(), source.as_str(), self.provider_id.as_str()),
            _ => ("target", self.identifier.clone(), source.as_str(), self.provider_id.as_str()),
        };
        // JSON tuple encoding prevents collisions regardless of destination syntax.
        let mode = if matches!(phase, Phase::Wakes) { "wake" } else { "full" };
        // A topic campaign publishes once per topic and an addressed Appwrite send collapses a
        // user's targets to the reserved `users/<id>` topic, so MQTT deliveries are keyed by the
        // wire destination alone. Keeping the planning phase or provider id in the key would
        // publish the same wire topic twice when a recipient is addressed two ways (users and
        // targets) or when two Appwrite provider rows are configured. The provider that resolves
        // first only labels the delivery.
        let key = if matches!(kind, "mqtt-topic" | "mqtt-user") {
            serde_json::to_string(&(kind, destination.as_str()))?
        } else {
            serde_json::to_string(&(kind, scope, purpose, destination.as_str()))?
        };
        Ok(Recipient {
            kind,
            source,
            destination,
            provider_id: &self.provider_id,
            provider_sequence: &self.provider_sequence,
            provider: &self.provider,
            user_id: &self.user_id,
            topic_id: &self.topic_id,
            mode,
            key,
        })
    }
}

pub(super) async fn advance(db: &D1Database, wake: &Wake) -> Result<bool> {
    let args = wake.args();
    let Some(plan) = db
        .prepare(format!(
            "SELECT p.phase,p.cursor,CAST(p.revision AS TEXT) AS revision,p.default_provider_id
         FROM platform_messaging_delivery_plans p
         JOIN platform_messaging_messages m
           ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
         WHERE (p.project_id,p.message_id,p.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
           AND p.phase NOT IN ('ready','failed') AND m.status='processing'"
        ))
        .bind_refs(args.iter())?
        .first::<Plan>(None)
        .await?
    else {
        return Ok(false);
    };

    if plan.default_provider_id.is_none() {
        return commit(db, wake, &plan, Vec::new(), Phase::Failed, "", "No enabled provider found.").await;
    }
    if matches!(plan.phase, Phase::Classify) {
        return classify(db, wake, &plan).await;
    }
    let rows = page(db, wake, &plan).await?;
    let recipients = rows.iter().map(|row| row.recipient(plan.phase)).collect::<Result<Vec<_>>>()?;
    let (next, cursor) = if rows.len() == PAGE {
        (plan.phase, rows.last().map_or("", |row| row.cursor.as_str()))
    } else {
        (plan.phase.next(), "")
    };
    let statements = stage(db, wake, &plan, &recipients)?;
    commit(db, wake, &plan, statements, next, cursor, "No valid recipients found.").await
}

async fn page(db: &D1Database, wake: &Wake, plan: &Plan) -> Result<Vec<Row>> {
    let source = match plan.phase {
        Phase::Topics => target_source(
            "printf('%020d',s.sequence)",
            "s.topic_id",
            "JOIN platform_messaging_subscribers s ON s.project_id=j.project_id
                AND s.provider_type=j.provider_type AND s.topic_id IN (SELECT value FROM json_each(j.topics))
             JOIN platform_messaging_targets t ON (t.project_id,t.user_id,t.id)=(s.project_id,s.user_id,s.target_id)",
            "1",
        ),
        Phase::Users => target_source(
            TARGET_ORDER,
            "''",
            "JOIN platform_messaging_targets t ON t.project_id=j.project_id",
            "t.user_id IN (SELECT value FROM json_each(j.users))",
        ),
        Phase::Targets => target_source(
            TARGET_ORDER,
            "''",
            "JOIN platform_messaging_targets t ON t.project_id=j.project_id",
            "t.id IN (SELECT value FROM json_each(j.targets))",
        ),
        Phase::Emails => "SELECT printf('%020d',CAST(e.key AS INTEGER)) AS cursor,e.value AS identifier,
            '' AS user_id,'' AS topic_id,j.default_provider_id AS provider_id,
            CAST(j.default_provider_sequence AS TEXT) AS provider_sequence,j.default_provider AS provider
          FROM job j JOIN json_each(j.data,'$.emails') e
          WHERE j.provider_type='email' AND e.type='text' AND e.value<>''"
            .into(),
        Phase::Targetless => "SELECT u.id AS cursor,u.id AS identifier,u.id AS user_id,'' AS topic_id,
            j.appwrite_provider_id AS provider_id,CAST(j.appwrite_provider_sequence AS TEXT) AS provider_sequence,
            'appwrite' AS provider
          FROM job j JOIN platform_users u ON u.project_id=j.project_id
          WHERE j.appwrite_provider_id IS NOT NULL AND u.id IN (SELECT value FROM json_each(j.users))
            AND NOT EXISTS (
                SELECT 1 FROM platform_messaging_targets t
                WHERE (t.project_id,t.user_id,t.provider_type)=(j.project_id,u.id,'push')
                  AND coalesce(json_extract(t.response,'$.expired'),0)=0
            )"
        .into(),
        Phase::Wakes => target_source(
            TARGET_ORDER,
            "''",
            "JOIN platform_messaging_targets t ON t.project_id=j.project_id",
            "j.provider_type='push' AND coalesce(p.provider,j.default_provider)='apns' AND EXISTS (
                SELECT 1 FROM platform_messaging_delivery_mqtt_users reached
                WHERE (reached.project_id,reached.message_id,reached.message_sequence,reached.user_id,reached.topic_id)
                    =(j.project_id,j.message_id,j.message_sequence,t.user_id,'')
            )",
        ),
        _ => unreachable!("only a planning phase can supply a page"),
    };
    let sql = format!(
        "WITH job AS (
            SELECT p.*,m.provider_type,m.topics,m.users,m.targets,m.data
            FROM platform_messaging_delivery_plans p JOIN platform_messaging_messages m
             ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
            WHERE (p.project_id,p.message_id,p.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
              AND p.revision=CAST(?4 AS INTEGER) AND m.status='processing'
         )
         SELECT * FROM ({source}) WHERE cursor>?5 ORDER BY cursor LIMIT {PAGE}"
    );
    db.prepare(sql)
        .bind_refs(wake.args().iter().chain([&D1Type::Text(&plan.revision), &D1Type::Text(&plan.cursor)]))?
        .all()
        .await?
        .results::<Row>()
}

fn target_source(cursor: &str, topic: &str, joins: &str, filter: &str) -> String {
    format!(
        "SELECT {cursor} AS cursor,t.identifier,t.user_id,{topic} AS topic_id,
                coalesce(p.id,j.default_provider_id) AS provider_id,
                CAST(coalesce(p.sequence,j.default_provider_sequence) AS TEXT) AS provider_sequence,
                coalesce(p.provider,j.default_provider) AS provider
         FROM job j {joins}
         LEFT JOIN platform_messaging_provider_catalog p ON (p.project_id,p.id)=(t.project_id,t.provider_id)
           AND p.channel=j.provider_type AND p.enabled=1
         WHERE ({filter}) AND t.provider_type=j.provider_type AND coalesce(t.identifier,'')<>''
           AND coalesce(json_extract(t.response,'$.expired'),0)=0"
    )
}

fn stage(db: &D1Database, wake: &Wake, plan: &Plan, recipients: &[Recipient<'_>]) -> Result<Vec<D1PreparedStatement>> {
    if recipients.is_empty() {
        return Ok(Vec::new());
    }
    let args = wake.args();
    let revision = D1Type::Text(&plan.revision);
    let body = serde_json::to_string(recipients)?;
    let data = D1Type::Text(&body);
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_messaging_delivery_recipients
             (project_id,message_id,message_sequence,kind,source,destination,provider_id,provider_sequence,
              provider,user_id,topic_id,mode,delivery_key)
         SELECT ?1,?2,CAST(?3 AS INTEGER),json_extract(r.value,'$.kind'),json_extract(r.value,'$.source'),
             json_extract(r.value,'$.destination'),json_extract(r.value,'$.provider_id'),
             CAST(json_extract(r.value,'$.provider_sequence') AS INTEGER),json_extract(r.value,'$.provider'),
             json_extract(r.value,'$.user_id'),json_extract(r.value,'$.topic_id'),json_extract(r.value,'$.mode'),
             json_extract(r.value,'$.key')
         FROM json_each(?5) r WHERE ({CURRENT})
           AND (
             json_extract(r.value,'$.kind') NOT IN ('mqtt-topic','mqtt-user')
             OR NOT EXISTS (
               SELECT 1 FROM platform_messaging_delivery_recipients x
               WHERE (x.project_id,x.message_id,x.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
                 AND x.kind=json_extract(r.value,'$.kind')
                 AND x.destination=json_extract(r.value,'$.destination')
             )
           )
         ON CONFLICT(project_id,message_id,message_sequence,delivery_key) DO NOTHING"
        ))
        .bind_refs(args.iter().chain([&revision, &data]))?;
    let mut statements = vec![insert];
    if recipients.iter().any(|recipient| recipient.kind.starts_with("mqtt-")) {
        let reach = db
            .prepare(format!(
                "INSERT INTO platform_messaging_delivery_mqtt_users
                (project_id,message_id,message_sequence,user_id,topic_id)
             SELECT ?1,?2,CAST(?3 AS INTEGER),json_extract(r.value,'$.user_id'),json_extract(r.value,'$.topic_id')
             FROM json_each(?5) r
             WHERE ({CURRENT}) AND json_extract(r.value,'$.kind') IN ('mqtt-user','mqtt-topic')
             ON CONFLICT(project_id,message_id,message_sequence,user_id,topic_id) DO NOTHING"
            ))
            .bind_refs(args.iter().chain([&revision, &data]))?;
        statements.push(reach);
    }
    Ok(statements)
}

async fn classify(db: &D1Database, wake: &Wake, plan: &Plan) -> Result<bool> {
    #[derive(Deserialize, Serialize)]
    struct Classification {
        key: String,
        mode: String,
    }

    let args = wake.args();
    let revision = D1Type::Text(&plan.revision);
    let classification = db
        .prepare(format!(
            "SELECT r.delivery_key AS key, CASE
            WHEN EXISTS (
                SELECT 1 FROM platform_messaging_delivery_mqtt_users reached
                WHERE (reached.project_id,reached.message_id,reached.message_sequence,reached.user_id,reached.topic_id)
                    =(r.project_id,r.message_id,r.message_sequence,r.user_id,'')
            ) THEN 'suppressed'
            WHEN r.topic_id<>'' AND EXISTS (
                SELECT 1 FROM platform_messaging_delivery_mqtt_users reached
                WHERE (reached.project_id,reached.message_id,reached.message_sequence,reached.user_id)
                    =(r.project_id,r.message_id,r.message_sequence,r.user_id)
            ) THEN 'wake' ELSE 'full' END AS mode
         FROM platform_messaging_delivery_recipients r
         WHERE {INSTANCE} AND ({CURRENT}) AND r.kind='target' AND r.provider='apns' AND r.delivery_key>?5
         ORDER BY r.delivery_key LIMIT {PAGE}"
        ))
        .bind_refs(args.iter().chain([&revision, &D1Type::Text(&plan.cursor)]))?
        .all()
        .await?
        .results::<Classification>()?;
    let mut statements = Vec::new();
    if classification.iter().any(|row| row.mode != "full") {
        let changes = serde_json::to_string(&classification)?;
        let update = db
            .prepare(format!(
                "UPDATE platform_messaging_delivery_recipients AS r SET mode=json_extract(change.value,'$.mode')
             FROM json_each(?5) change
             WHERE (r.project_id,r.message_id,r.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
               AND r.delivery_key=json_extract(change.value,'$.key') AND ({CURRENT})"
            ))
            .bind_refs(args.iter().chain([&revision, &D1Type::Text(&changes)]))?;
        statements.push(update);
    }
    let (next, cursor) = if classification.len() == PAGE {
        (Phase::Classify, classification.last().map_or("", |row| row.key.as_str()))
    } else {
        (Phase::Wakes, "")
    };
    commit(db, wake, plan, statements, next, cursor, "No valid recipients found.").await
}

async fn commit(
    db: &D1Database,
    wake: &Wake,
    plan: &Plan,
    mut statements: Vec<D1PreparedStatement>,
    next: Phase,
    cursor: &str,
    failure: &str,
) -> Result<bool> {
    let args = wake.args();
    let revision = D1Type::Text(&plan.revision);
    let advance = db
        .prepare(format!(
            "UPDATE platform_messaging_delivery_plans SET phase=CASE WHEN ?5='ready' AND NOT EXISTS (
                 SELECT 1 FROM platform_messaging_delivery_recipients WHERE {INSTANCE} AND mode<>'suppressed'
             ) THEN 'failed' ELSE ?5 END,cursor=?6,revision=revision+1,touched_at_ms={NOW_MS}
         WHERE {INSTANCE} AND revision=CAST(?4 AS INTEGER) RETURNING phase"
        ))
        .bind_refs(args.iter().chain([&revision, &D1Type::Text(next.name()), &D1Type::Text(cursor)]))?;
    let index = statements.len();
    statements.push(advance);
    if matches!(next, Phase::Ready | Phase::Failed) {
        let fail = db
            .prepare(format!(
                "UPDATE platform_messaging_messages SET status='failed',delivery_errors=json_array(?5),
                    updated_at={STAMP},revision=revision+1
             WHERE (project_id,id,sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND status='processing'
               AND changes()=1 AND EXISTS (
                 SELECT 1 FROM platform_messaging_delivery_plans WHERE {INSTANCE} AND revision=CAST(?4 AS INTEGER)+1
                    AND phase='failed'
               )"
            ))
            .bind_refs(args.iter().chain([&revision, &D1Type::Text(failure)]))?;
        statements.push(fail);
    }
    #[derive(Deserialize)]
    struct Transition {
        phase: Phase,
    }
    let result = db.batch(statements).await?;
    Ok(result[index]
        .results::<Transition>()?
        .first()
        .is_some_and(|row| !matches!(row.phase, Phase::Ready | Phase::Failed)))
}
