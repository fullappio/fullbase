use worker::d1::{D1Database, D1PreparedStatement};

pub(super) fn allocate(db: &D1Database, guard: &str) -> D1PreparedStatement {
    db.prepare(format!(
        "INSERT INTO platform_compute_deployment_sequences(project_id,last_sequence)
         SELECT ?1,1 WHERE {guard}
         ON CONFLICT(project_id) DO UPDATE SET last_sequence=last_sequence+1"
    ))
}

pub(super) const CURRENT: &str =
    "(SELECT CAST(last_sequence AS TEXT) FROM platform_compute_deployment_sequences WHERE project_id=?1)";
