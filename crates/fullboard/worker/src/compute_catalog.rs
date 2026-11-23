use serde::{Deserialize, Serialize};
use worker::{
    Result,
    d1::{D1Database, D1Type},
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Function,
    Site,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Site => "site",
        }
    }

    pub(crate) fn from_parameter(value: &str) -> Option<Self> {
        match value {
            "function" => Some(Self::Function),
            "site" => Some(Self::Site),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Selection {
    pub(crate) resource_sequence: String,
    pub(crate) revision: String,
    pub(crate) deployment_id: Option<String>,
    pub(crate) deployment_sequence: Option<String>,
}

pub(crate) async fn resolve(
    db: &D1Database,
    project: &str,
    kind: Kind,
    resource: &str,
    branch: Option<&str>,
) -> Result<Option<Selection>> {
    db.prepare(
        "SELECT r.source_sequence AS resource_sequence,r.revision,
                d.id AS deployment_id,d.source_sequence AS deployment_sequence
         FROM platform_compute_resources r
         LEFT JOIN platform_compute_deployments d ON d.rowid = (
            SELECT b.rowid FROM platform_compute_deployments b
            WHERE b.project_id=r.project_id AND b.resource_kind=r.kind
              AND b.resource_id=r.id AND b.resource_sequence=r.source_sequence
              AND ((?4='' AND b.id=r.active_deployment_id)
                   OR (?4<>'' AND b.provider_branch=?4 AND b.status='ready' AND b.installation_id<>''))
            ORDER BY b.created_at_ms DESC,length(b.source_sequence) DESC,b.source_sequence DESC,b.id DESC LIMIT 1
         )
         WHERE r.project_id=?1 AND r.kind=?2 AND r.id=?3",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(kind.name()),
            D1Type::Text(resource),
            branch.map_or(D1Type::Null, D1Type::Text),
        ]
        .iter(),
    )?
    .first(None)
    .await
}

pub(crate) fn still_current(parameter: usize) -> String {
    format!(
        "(?{parameter} IS NULL OR EXISTS (
            SELECT 1 FROM platform_compute_resources
            WHERE project_id=?1 AND kind=json_extract(?{parameter},'$.kind')
              AND id=json_extract(?{parameter},'$.id') AND revision=json_extract(?{parameter},'$.revision')
        ))"
    )
}
