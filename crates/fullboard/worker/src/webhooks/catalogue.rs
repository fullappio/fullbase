//! Project event catalogue and the webhook event-name rules.
//!
//! The validator mirrors `Appwrite\Event\Validator\Event` over
//! `app/config/events.php`: a name has two to seven dot-separated segments, a
//! known top-level resource, optional nested resources, and a trailing action
//! with an optional attribute. Resource positions carry IDs or `*`.
//!
//! Delivery matching mirrors the reference worker: a subscription matches when
//! its exact string appears in the event names the reference generates for the
//! outbox event, including wildcard aliases and the `databases` / `tablesdb`
//! compatibility names.

use std::collections::{BTreeSet, HashMap};

use worker::{Result, d1::D1Database};

pub(super) struct Spec {
    path: &'static str,
    resource: bool,
    children: &'static [&'static str],
}

impl Spec {
    fn child(&self, name: &str) -> Option<&'static str> {
        self.children.iter().copied().find(|child| *child == name)
    }
}

const fn spec(path: &'static str, resource: bool, children: &'static [&'static str]) -> Spec {
    Spec { path, resource, children }
}

static SPECS: &[Spec] = &[
    spec(
        "",
        false,
        &[
            "users",
            "databases",
            "tablesdb",
            "documentsdb",
            "vectorsdb",
            "buckets",
            "teams",
            "sites",
            "functions",
            "messages",
            "topics",
            "providers",
            "schedules",
            "rules",
            "monitors",
            "reports",
            "videos",
            "projects",
        ],
    ),
    spec("users", true, &["sessions", "recovery", "verification", "targets", "tokens", "create", "delete", "update"]),
    spec("users.sessions", true, &["create", "delete"]),
    spec("users.recovery", true, &["create", "update"]),
    spec("users.verification", true, &["create", "update"]),
    spec("users.targets", true, &["create", "update", "delete"]),
    spec("users.tokens", true, &["create"]),
    spec(
        "users.update",
        false,
        &[
            "email",
            "name",
            "password",
            "status",
            "prefs",
            "phone",
            "mfa",
            "labels",
            "verification",
            "impersonator",
            "avatar",
        ],
    ),
    spec("databases", true, &["tables", "collections", "create", "update", "delete"]),
    spec("databases.tables", true, &["rows", "indexes", "columns", "create", "update", "delete"]),
    spec("databases.tables.rows", true, &["create", "update", "upsert", "delete"]),
    spec("databases.tables.indexes", true, &["create", "update", "delete"]),
    spec("databases.tables.columns", true, &["create", "delete", "update"]),
    spec("databases.collections", true, &["documents", "indexes", "attributes", "create", "update", "delete"]),
    spec("databases.collections.documents", true, &["create", "update", "upsert", "delete"]),
    spec("databases.collections.indexes", true, &["create", "delete", "update"]),
    spec("databases.collections.attributes", true, &["create", "update", "delete"]),
    spec("tablesdb", true, &["tables", "create", "update", "delete"]),
    spec("tablesdb.tables", true, &["rows", "indexes", "columns", "create", "update", "delete"]),
    spec("tablesdb.tables.rows", true, &["create", "update", "upsert", "delete"]),
    spec("tablesdb.tables.indexes", true, &["create", "update", "delete"]),
    spec("tablesdb.tables.columns", true, &["create", "delete", "update"]),
    spec("documentsdb", true, &["collections", "create", "update", "delete"]),
    spec("documentsdb.collections", true, &["documents", "indexes", "attributes", "create", "update", "delete"]),
    spec("documentsdb.collections.documents", true, &["create", "update", "upsert", "delete"]),
    spec("documentsdb.collections.indexes", true, &["create", "delete", "update"]),
    spec("documentsdb.collections.attributes", true, &["create", "update", "delete"]),
    spec("vectorsdb", true, &["collections", "create", "update", "delete"]),
    spec("vectorsdb.collections", true, &["documents", "indexes", "attributes", "create", "update", "delete"]),
    spec("vectorsdb.collections.documents", true, &["create", "update", "upsert", "delete"]),
    spec("vectorsdb.collections.indexes", true, &["create", "delete", "update"]),
    spec("vectorsdb.collections.attributes", true, &["create", "update", "delete"]),
    spec("buckets", true, &["files", "create", "delete", "update"]),
    spec("buckets.files", true, &["create", "delete", "update"]),
    spec("teams", true, &["memberships", "create", "delete", "update"]),
    spec("teams.memberships", true, &["create", "delete", "update"]),
    spec("teams.memberships.update", false, &["status"]),
    spec("teams.update", false, &["prefs"]),
    spec("sites", true, &["deployments", "create", "delete", "update"]),
    spec("sites.deployments", true, &["create", "delete", "update"]),
    spec("functions", true, &["deployments", "executions", "create", "delete", "update"]),
    spec("functions.deployments", true, &["create", "delete", "update"]),
    spec("functions.executions", true, &["create", "delete", "update"]),
    spec("messages", true, &["create", "update"]),
    spec("topics", true, &["create", "update", "delete", "subscribers"]),
    spec("topics.subscribers", true, &["create", "delete"]),
    spec("providers", true, &["create", "update", "delete"]),
    spec("schedules", true, &["create"]),
    spec("rules", true, &["create", "delete", "update"]),
    spec("monitors", true, &["alerts"]),
    spec("monitors.alerts", true, &["firing", "resolved", "acknowledged", "unacknowledged"]),
    spec("reports", true, &["create", "update", "delete", "insights"]),
    spec("reports.insights", true, &["create", "update", "delete"]),
    spec("videos", true, &["renditions", "captions", "timelines", "create", "update", "delete"]),
    spec("videos.renditions", true, &["create", "update", "delete"]),
    spec("videos.captions", true, &["create", "update", "delete"]),
    spec("videos.timelines", false, &["update"]),
    spec("projects", true, &["profiles"]),
    spec("projects.profiles", true, &["create", "update", "delete"]),
];

fn node(path: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|spec| spec.path == path)
}

fn child(path: &str, name: &str) -> Option<&'static str> {
    node(path).and_then(|spec| spec.child(name))
}

fn resource_child(path: &str, name: &str) -> bool {
    child(path, name).is_some_and(|name| {
        let path = if path.is_empty() { name.to_owned() } else { format!("{path}.{name}") };
        node(&path).is_some_and(|spec| spec.resource)
    })
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() { name.to_owned() } else { format!("{path}.{name}") }
}

/// Exact port of the reference event validator, including its quirk of ignoring
/// trailing segments when no nested resource applies.
pub(super) fn valid(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    let count = parts.len();
    if !(2..=7).contains(&count) {
        return false;
    }
    let kind = parts[0];
    let resource = parts[1];
    if kind.is_empty() || resource.is_empty() {
        return false;
    }
    let Some(root) = node(kind) else { return false };

    let has_sub = count > 3 && root.resource && resource_child(kind, parts[2]);
    let has_sub_sub =
        count > 5 && has_sub && resource_child(&join(kind, parts[2]), parts.get(4).copied().unwrap_or_default());

    let sub_type = has_sub.then(|| parts[2]);
    let sub_resource = has_sub.then(|| parts[3]);
    let sub_sub_type = has_sub_sub.then(|| parts[4]);
    let sub_sub_resource = has_sub_sub.then(|| parts[5]);

    let attribute = if has_sub && !has_sub_sub && count == 6 {
        Some(parts[5])
    } else if !has_sub && count == 4 {
        Some(parts[3])
    } else {
        None
    };

    let action = if !has_sub && count > 2 {
        Some(parts[2])
    } else if has_sub_sub {
        parts.get(6).copied()
    } else if has_sub && count > 4 {
        Some(parts[4])
    } else {
        None
    };

    let action = action.filter(|action| !action.is_empty());
    let attribute = attribute.filter(|attribute| !attribute.is_empty());

    if let Some(sub_type) = sub_type.filter(|sub_type| !sub_type.is_empty()) {
        let prefix = join(kind, sub_type);
        let actions = if let Some(sub_sub_type) = sub_sub_type.filter(|sub| !sub.is_empty()) {
            join(&prefix, sub_sub_type)
        } else {
            prefix.clone()
        };
        let Some(actions_node) = node(&actions) else { return false };
        if let Some(action) = action
            && actions_node.child(action).is_none()
        {
            return false;
        }
        if sub_resource.is_none_or(str::is_empty) || node(&prefix).is_none() {
            return false;
        }
        if let Some(attribute) = attribute {
            let Some(action) = action else { return false };
            let Some(actions_node) = node(&actions) else { return false };
            if actions_node.child(action).is_none() {
                return false;
            }
            let action_path = join(&actions, action);
            if child(&action_path, attribute).is_none() {
                return false;
            }
        }
        if sub_sub_resource.is_some_and(str::is_empty) {
            return false;
        }
        return true;
    }

    if let Some(action) = action {
        if child(kind, action).is_none() {
            return false;
        }
        if let Some(attribute) = attribute {
            let action_path = join(kind, action);
            if child(&action_path, attribute).is_none() {
                return false;
            }
        }
    } else if attribute.is_some() {
        // An attribute without an action never names a catalogue entry.
        return false;
    }
    true
}

#[derive(Debug)]
struct Parsed {
    levels: Vec<(String, String)>,
    action: Option<String>,
    attribute: Option<String>,
}

fn parse(event: &str) -> Option<Parsed> {
    let parts: Vec<&str> = event.split('.').collect();
    if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
        return None;
    }
    let mut levels = vec![(parts[0].to_owned(), parts[1].to_owned())];
    let mut position = 2;
    loop {
        let path = levels.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>().join(".");
        if position + 1 < parts.len()
            && !parts[position].is_empty()
            && !parts[position + 1].is_empty()
            && resource_child(&path, parts[position])
        {
            levels.push((parts[position].to_owned(), parts[position + 1].to_owned()));
            position += 2;
        } else {
            break;
        }
    }
    let tail = &parts[position..];
    let (action, attribute) = match tail {
        [] => (None, None),
        [action] => (Some((*action).to_owned()), None),
        [action, attribute] => (Some((*action).to_owned()), Some((*attribute).to_owned())),
        _ => return None,
    };
    if action.as_deref().is_none_or(str::is_empty) {
        return None;
    }
    let action = action.filter(|action| {
        let path = levels.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>().join(".");
        child(&path, action).is_some()
    });
    Some(Parsed { levels, action, attribute })
}

fn alternate(levels: &[(String, String)], kind: &str, tables: bool) -> Vec<(String, String)> {
    levels
        .iter()
        .enumerate()
        .map(|(index, (name, id))| {
            let name = match (index, name.as_str()) {
                (0, _) if index == 0 => kind.to_owned(),
                (1, "collections" | "tables") => {
                    if tables {
                        "tables".to_owned()
                    } else {
                        "collections".to_owned()
                    }
                }
                (1, other) => other.to_owned(),
                (2, "documents" | "rows") => {
                    if tables {
                        "rows".to_owned()
                    } else {
                        "documents".to_owned()
                    }
                }
                (2, "attributes" | "columns") => {
                    if tables {
                        "columns".to_owned()
                    } else {
                        "attributes".to_owned()
                    }
                }
                (_, other) => other.to_owned(),
            };
            (name, id.clone())
        })
        .collect()
}

fn variants_for(levels: &[(String, String)], action: Option<&str>, attribute: Option<&str>) -> Vec<String> {
    let count = levels.len();
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for depth in (1..=count).rev() {
        let mut suffixes = Vec::new();
        if depth == count {
            if let Some(action) = action {
                if let Some(attribute) = attribute {
                    suffixes.push(format!(".{action}.{attribute}"));
                }
                suffixes.push(format!(".{action}"));
            }
        }
        suffixes.push(String::new());
        for suffix in suffixes {
            let masks: &[usize] = match depth {
                1 => &[0, 1],
                2 => &[0, 3, 2, 1],
                3 if levels[0].0 == "tablesdb" => &[0, 7, 1, 2, 3, 4, 5, 6],
                3 => &[0, 7, 2, 3, 1, 4, 5, 6],
                _ => &[],
            };
            for mask in masks {
                let base = levels
                    .iter()
                    .take(depth)
                    .enumerate()
                    .flat_map(|(index, (kind, id))| {
                        [kind.as_str(), if mask & (1 << index) == 0 { id.as_str() } else { "*" }]
                    })
                    .collect::<Vec<_>>()
                    .join(".");
                let name = base + &suffix;
                if seen.insert(name.clone()) {
                    result.push(name);
                }
            }
        }
    }
    result
}

async fn database_kind(db: &D1Database, project: &str, database: &str) -> Result<String> {
    use worker::d1::D1Type;
    Ok(db
        .prepare("SELECT type FROM platform_database_catalog WHERE project_id=?1 AND id=?2")
        .bind_refs([project, database].map(D1Type::Text).iter())?
        .first::<String>(Some("type"))
        .await?
        .unwrap_or_default())
}

/// All names the reference publishes for an outbox event, including the legacy
/// `databases` / `tablesdb` aliases. A webhook matches when its configured name
/// equals one of them.
pub(super) async fn variants(db: &D1Database, project: &str, event: &str) -> Result<Vec<String>> {
    let Some(parsed) = parse(event) else { return Ok(vec![event.to_owned()]) };
    let action = parsed.action.as_deref();
    let attribute = parsed.attribute.as_deref();
    let kind = parsed.levels[0].0.clone();
    let groups: Vec<Vec<(String, String)>> = match kind.as_str() {
        "databases" => {
            let legacy = alternate(&parsed.levels, "databases", false);
            let tables = alternate(&parsed.levels, "databases", true);
            let native = alternate(&parsed.levels, "tablesdb", true);
            let kind = if parsed.levels.len() > 1 {
                database_kind(db, project, &parsed.levels[0].1).await?
            } else {
                String::new()
            };
            if kind == "tablesdb" {
                vec![native, legacy, tables]
            } else if parsed.levels.get(1).is_some_and(|(name, _)| name == "tables") {
                vec![tables, legacy]
            } else {
                vec![legacy, tables]
            }
        }
        "tablesdb" => vec![
            parsed.levels.clone(),
            alternate(&parsed.levels, "databases", false),
            alternate(&parsed.levels, "databases", true),
        ],
        _ => vec![parsed.levels.clone()],
    };
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for group in groups {
        for name in variants_for(&group, action, attribute) {
            if seen.insert(name.clone()) {
                result.push(name);
            }
        }
    }
    if result.is_empty() {
        result.push(event.to_owned());
    }
    Ok(result)
}

/// Delivery-side match. The candidate table holds one row per enabled webhook;
/// this decides whether the subscription actually covers the event.
pub(super) fn matches(configured: &[String], variants: &[String]) -> bool {
    let variants: HashMap<&str, ()> = variants.iter().map(|name| (name.as_str(), ())).collect();
    configured.iter().any(|name| variants.contains_key(name.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_reference_event_names() {
        for event in [
            "users.*.create",
            "users.42.update.email",
            "users.42.sessions.*.delete",
            "databases.*.collections.*.documents.*.create",
            "databases.db.tables.tbl.rows.row.update",
            "tablesdb.db.tables.tbl.rows.*.upsert",
            "buckets.*.files.*.create",
            "teams.*.memberships.*.update.status",
            "videos.*.renditions.*.delete",
            "monitors.*.alerts.*.firing",
        ] {
            assert!(valid(event), "{event}");
        }
    }

    #[test]
    fn rejects_unknown_events() {
        for event in [
            "users.*.nope",
            "users.*.sessions.*.nope",
            "databases.*.collections.*.documents.*.nope",
            "webhooks.*.create",
            "users",
            "users.42.update.nope",
            "",
        ] {
            assert!(!valid(event), "{event}");
        }
    }

    #[test]
    fn variants_include_wildcard_prefixes() {
        let parsed = parse("databases.db.collections.col.documents.doc.create").unwrap();
        let names = variants_for(&parsed.levels, parsed.action.as_deref(), parsed.attribute.as_deref());
        assert!(names.contains(&"databases.db.collections.col.documents.doc.create".to_owned()));
        assert!(names.contains(&"databases.*.collections.*.documents.*.create".to_owned()));
        assert!(names.contains(&"databases.db.collections.col".to_owned()));
        assert!(names.contains(&"databases.*".to_owned()));
    }

    #[test]
    fn variants_cover_every_project_event_family() {
        for (event, expected) in [
            ("users.user-1.create", "users.*.create"),
            ("teams.team-1.create", "teams.*.create"),
            ("teams.team-1.memberships.member-1.update.status", "teams.*.memberships.*.update.status"),
            ("buckets.bucket-1.files.file-1.create", "buckets.*.files.*.create"),
            ("projects.project-1.profiles.profile-1.create", "projects.*.profiles.*.create"),
            (
                "databases.database-1.collections.collection-1.documents.document-1.create",
                "databases.*.collections.*.documents.*.create",
            ),
            ("databases.database-1.tables.table-1.rows.row-1.create", "databases.*.tables.*.rows.*.create"),
            ("tablesdb.database-1.tables.table-1.rows.row-1.create", "tablesdb.*.tables.*.rows.*.create"),
        ] {
            let parsed = parse(event).unwrap();
            let names = variants_for(&parsed.levels, parsed.action.as_deref(), parsed.attribute.as_deref());
            assert!(names.contains(&event.to_owned()), "{event} is missing from its own variants");
            assert!(matches(&[expected.to_owned()], &names), "{expected} does not match {event}");
        }
    }

    #[test]
    fn a_subscription_does_not_match_an_unrelated_family() {
        let parsed = parse("users.user-1.create").unwrap();
        let names = variants_for(&parsed.levels, parsed.action.as_deref(), parsed.attribute.as_deref());
        assert!(!matches(&["buckets.*.files.*.create".to_owned()], &names));
        assert!(!matches(&["users.*.delete".to_owned()], &names));
        assert!(matches(&["users.user-1.create".to_owned()], &names));
    }
}
