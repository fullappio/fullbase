// Usage: node crates/fullboard/migration/fixtures/alerts-proof.mjs
//
// Applies every D1 migration to an in-memory SQLite database and drives the SQL
// the alerts worker runs: monitor and alert lists, gets, search, pagination,
// cursor order, project isolation, usage and probe monitor create/update/delete
// with their audit rows, the acknowledgement transition and its event, the
// refusal on a resolved alert, the usage aggregation, and the scheduled
// evaluator: due selection, the per-run batch, lease claims and expiry, pause,
// probe success/failure/recovery with replay dedupe, usage thresholds, and
// project-scoped evaluation with colliding IDs. No external service and no
// binary needed.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const migrations = resolve(here, "../../worker/migrations");
const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON;");
for (const file of readdirSync(migrations).filter((name) => name.endsWith(".sql")).sort()) {
  db.exec(readFileSync(resolve(migrations, file), "utf8"));
}

const passed = [];
const pass = (scenario) => {
  passed.push(scenario);
  console.log("pass", scenario);
};

const project = "parity-alerts";
const other = "parity-alerts-other";
const stamp = "2026-03-01T00:00:00.000+00:00";
const later = "2026-03-01T01:00:00.000+00:00";

db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(project);
db.prepare("INSERT INTO platform_projects(id) VALUES(?)").run(other);

// The worker's monitor create statement, minus the sequence (the trigger allocates it).
const insertMonitor = db.prepare(`
  INSERT INTO platform_monitors
    (project_id,id,name,team_id,type,resource_type,resource_id,metric,comparator,threshold,
     window_seconds,cooldown_seconds,notify,severity,enabled,status,value,alert_id,
     evaluated_at,triggered_at,rules,created_at,updated_at)
  VALUES (?1,?2,?3,'', 'usage',?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'ok',NULL,'','',NULL,?14,?15,?16)
`);
const insertAlert = db.prepare(`
  INSERT INTO platform_monitor_alerts
    (project_id,id,monitor_id,name,status,type,resource_type,resource_id,metric,comparator,
     threshold,value,peak,notifications,rules,severity,resolved_at,created_at,updated_at)
  VALUES (?1,?2,?3,?4,?5,'usage',?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
`);

insertMonitor.run(project, "monitor-a", "Nightly bandwidth", "project", project, "network.outbound", "greaterThan", 5_000_000, 3600, 3600, '["owner"]', "warning", 1, '["{\\"method\\":\\"greaterThan\\",\\"attribute\\":\\"network.outbound\\",\\"values\\":[5000000]}"]', stamp, stamp);
insertMonitor.run(project, "monitor-b", "Bucket storage", "bucket", "storefront", "storage", "greaterThan", 1_000_000, 3600, 3600, '["owner"]', "critical", 1, '["{\\"method\\":\\"greaterThan\\",\\"attribute\\":\\"storage\\",\\"values\\":[1000000]}"]', stamp, stamp);
insertMonitor.run(other, "monitor-other", "Foreign", "project", other, "network.outbound", "greaterThan", 1, 3600, 3600, '["owner"]', "warning", 1, "[]", stamp, stamp);

insertAlert.run(project, "alert-open", "monitor-a", "Nightly bandwidth", "firing", "project", project, "network.outbound", "greaterThan", 5_000_000, 7_000_000, 9_000_000, 1, "[]", "warning", null, stamp, stamp);
insertAlert.run(project, "alert-resolved", "monitor-a", "Nightly bandwidth", "resolved", "project", project, "network.outbound", "greaterThan", 5_000_000, 6_000_000, 7_000_000, 1, "[]", "warning", later, stamp, later);
insertAlert.run(other, "alert-other", "monitor-other", "Foreign", "firing", "project", other, "network.outbound", "greaterThan", 1, 2, 2, 1, "[]", "warning", null, stamp, stamp);

// 1. Per-project sequences start at 1 and never expose another project's counter.
assert.deepEqual(
  db.prepare("SELECT id,sequence FROM platform_monitors WHERE project_id=? ORDER BY sequence").all(project)
    .map((row) => [row.id, row.sequence]),
  [["monitor-a", 1], ["monitor-b", 2]],
);
assert.equal(db.prepare("SELECT sequence FROM platform_monitors WHERE project_id=? AND id='monitor-other'").get(other).sequence, 1);
pass("monitor sequences are per project");

// 2. The worker's monitor list: project filter, order by $sequence, limit and total.
const monitorList = (limit = 25, offset = 0) => db.prepare(`
  SELECT id FROM platform_monitors WHERE project_id=?1
  ORDER BY sequence ASC, id ASC LIMIT ?2 OFFSET ?3
`).all(project, limit, offset).map((row) => row.id);
const monitorTotal = (search) => db.prepare(`
  SELECT count(*) AS total FROM (
    SELECT 1 FROM platform_monitors m
    WHERE m.project_id=?1 ${search ? "AND m.rowid IN (SELECT rowid FROM platform_monitor_search WHERE platform_monitor_search MATCH ?2)" : ""}
    LIMIT 5000
  )
`).get(...(search ? [project, search] : [project])).total;

assert.deepEqual(monitorList(), ["monitor-a", "monitor-b"]);
assert.equal(monitorTotal(), 2);
assert.equal(monitorTotal('"Nightly"'), 1);
assert.deepEqual(
  db.prepare(`
    SELECT id FROM platform_monitors
    WHERE project_id=? AND rowid IN (SELECT rowid FROM platform_monitor_search WHERE platform_monitor_search MATCH ?)
  `).all(project, '"Nightly"').map((row) => row.id),
  ["monitor-a"],
);
pass("monitor list, total and search");

// 3. Cursor pagination over (sequence, id) as the worker builds it.
const cursor = db.prepare(`
  SELECT json_array(sequence,id) AS sort FROM platform_monitors WHERE project_id=? AND id=?
`).get(project, "monitor-a").sort;
assert.deepEqual(JSON.parse(cursor), [1, "monitor-a"]);
assert.deepEqual(db.prepare(`
  SELECT id FROM platform_monitors WHERE project_id=?1
    AND ((sequence > ?2) OR (sequence = ?2 AND id > ?3))
  ORDER BY sequence ASC, id ASC LIMIT 1
`).all(project, 1, "monitor-a").map((row) => row.id), ["monitor-b"]);
assert.deepEqual(monitorList(1, 1), ["monitor-b"]);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitors WHERE project_id=?").get(other).total, 1);
pass("monitor pagination and isolation");

// 4. Monitor get is scoped to the project.
assert.equal(db.prepare("SELECT name FROM platform_monitors WHERE project_id=? AND id=?").get(other, "monitor-a"), undefined);
assert.equal(db.prepare("SELECT name FROM platform_monitors WHERE project_id=? AND id=?").get(project, "monitor-a").name, "Nightly bandwidth");
pass("monitor get isolation");

// 5. The worker's alert list: status filter, order by sequence, total.
const alertList = (status) => db.prepare(`
  SELECT id,status FROM platform_monitor_alerts
  WHERE project_id=? AND status=? ORDER BY sequence ASC, id ASC
`).all(project, status).map((row) => [row.id, row.status]);
assert.deepEqual(alertList("firing"), [["alert-open", "firing"]]);
assert.deepEqual(alertList("resolved"), [["alert-resolved", "resolved"]]);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE project_id=?").get(project).total, 2);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE project_id=?").get(other).total, 1);
pass("alert list, status filter and isolation");

// 6. Alert get and search over the alert's own fields.
assert.equal(db.prepare("SELECT status FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(other, "alert-open"), undefined);
assert.deepEqual(
  db.prepare("SELECT id FROM platform_monitor_alerts WHERE project_id=? AND rowid IN (SELECT rowid FROM platform_monitor_alert_search WHERE platform_monitor_alert_search MATCH ?)")
    .all(project, '"monitor-a"').map((row) => row.id).sort(),
  ["alert-open", "alert-resolved"],
);
pass("alert get and search isolation");

// 7. Acknowledgement transition: the guarded update and its outbox event.
const acknowledge = (alertId, actor, acknowledged) => {
  const now = "2026-03-02T00:00:00.000+00:00";
  const state = acknowledged ? [now, actor, "Ada"] : [null, "", ""];
  const updated = db.prepare(`
    UPDATE platform_monitor_alerts
    SET acknowledged_at=?3, acknowledged_by=?4, acknowledged_by_name=?5, updated_at=?6
    WHERE project_id=?1 AND id=?2 AND status='firing'
    RETURNING project_id,id,monitor_id,status,acknowledged_at,acknowledged_by,acknowledged_by_name,updated_at
  `).get(project, alertId, ...state, now);
  if (!updated) return null;
  const outbox = db.prepare(`
    INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
    SELECT project_id,?2,'monitors.'||monitor_id||'.alerts.'||id||'.'||?3,'alert.update','alert/'||id,
           json_object('$id',id,'status',status,'acknowledgedAt',acknowledged_at,
                       'acknowledgedBy',acknowledged_by,'acknowledgedByName',acknowledged_by_name),?4
    FROM platform_monitor_alerts WHERE project_id=?1 AND id=?5 AND changes()=1
  `).run(project, actor, acknowledged ? "acknowledged" : "unacknowledged", now, alertId);
  return { updated, outbox: outbox.changes };
};
const acknowledged = acknowledge("alert-open", "user-1", true);
assert.equal(acknowledged.updated.acknowledged_by, "user-1");
assert.equal(acknowledged.updated.acknowledged_by_name, "Ada");
assert.equal(acknowledged.updated.status, "firing");
assert.equal(acknowledged.outbox, 1);
const event = db.prepare("SELECT event,audit_event,audit_resource,payload FROM platform_outbox WHERE event LIKE 'monitors.%'").get();
assert.equal(event.event, "monitors.monitor-a.alerts.alert-open.acknowledged");
assert.equal(event.audit_event, "alert.update");
assert.equal(event.audit_resource, "alert/alert-open");
assert.equal(JSON.parse(event.payload).acknowledgedBy, "user-1");
pass("acknowledge transition, event and audit");
acknowledge("alert-open", "user-2", false);
assert.equal(db.prepare("SELECT acknowledged_at FROM platform_monitor_alerts WHERE id='alert-open'").get().acknowledged_at, null);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE '%unacknowledged'").get().total, 1);
pass("unacknowledge transition");

// 8. Invalid transition: a resolved alert refuses the change and the guard writes nothing.
const resolved = db.prepare("SELECT status FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(project, "alert-resolved");
assert.equal(resolved.status, "resolved");
const refused = db.prepare(`
  UPDATE platform_monitor_alerts SET acknowledged_at=?,acknowledged_by=?,acknowledged_by_name=?,updated_at=?
  WHERE project_id=? AND id=? AND status='firing' RETURNING id
`).get(later, "user-1", "Ada", later, project, "alert-resolved");
assert.equal(refused, undefined);
assert.equal(db.prepare("SELECT acknowledged_at FROM platform_monitor_alerts WHERE id='alert-resolved'").get().acknowledged_at, null);
pass("resolved alert refuses acknowledgement");

// 9. Usage aggregation: counters sum their window, gauges take their latest sample,
//    a series with no rows has no point, and another project never leaks in.
const end = 1_772_000_400_000;
const metric = (projectId, metricName, resourceType, resourceId, kind, timeMs, value) => db.prepare(`
  INSERT INTO platform_monitor_usage_metrics(project_id,metric,resource_type,resource_id,kind,time_ms,value)
  VALUES (?,?,?,?,?,?,?)
`).run(projectId, metricName, resourceType, resourceId, kind, timeMs, value);
metric(project, "network.outbound", "", "", "counter", end - 600_000, 100);
metric(project, "network.outbound", "", "", "counter", end - 300_000, 200);
metric(project, "network.outbound", "", "", "counter", end - 7_200_000, 999);
metric(project, "storage", "bucket", "storefront", "gauge", end - 60_000, 4096);
metric(other, "network.outbound", "", "", "counter", end - 300_000, 555);

const counter = db.prepare(`
  SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
  WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
    AND kind='counter' AND time_ms>=?3 AND time_ms<?4
`).get(project, "network.outbound", end - 3_600_000, end);
assert.deepEqual([counter.samples, counter.total], [2, 300]);
const scope = db.prepare(`
  SELECT value,time_ms FROM platform_monitor_usage_metrics
  WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4 AND time_ms<=?5
  ORDER BY time_ms DESC LIMIT 1
`).get(project, "storage", "bucket", "storefront", end);
assert.equal(scope.value, 4096);
assert.equal(db.prepare(`
  SELECT count(*) AS total FROM platform_monitor_usage_metrics
  WHERE project_id=? AND metric='storage' AND resource_type='bucket'
`).get(other).total, 0);
pass("usage counter sum, gauge sample and isolation");

// 10. Monitor create: the worker insert plus its audit, duplicate refused, searchable.
const created = (() => {
  const now = "2026-03-03T00:00:00.000+00:00";
  const inserted = db.prepare(`
    INSERT INTO platform_monitors
      (project_id,id,name,team_id,type,resource_type,resource_id,metric,comparator,threshold,
       window_seconds,cooldown_seconds,notify,severity,enabled,status,value,alert_id,
       evaluated_at,triggered_at,rules,created_at,updated_at)
    VALUES (?1,?2,?3,'','usage',?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'ok',NULL,'','',NULL,?14,?15,?16)
    ON CONFLICT (project_id,id) DO NOTHING
    RETURNING id,sequence
  `).get(project, "monitor-created", "Created monitor", "project", project, "network.requests", "lessThan", 10, 600, 900, '["owner"]', "info", 0, "[]", now, now);
  if (!inserted) return null;
  db.prepare(`
    INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
    SELECT project_id,?2,'','monitor.create','monitor/'||id,json_object('$id',id,'name',name),?3
    FROM platform_monitors WHERE project_id=?1 AND id=?4 AND changes()=1
  `).run(project, "", now, "monitor-created");
  return inserted;
})();
assert.equal(db.prepare("SELECT sequence FROM platform_monitors WHERE id=?").get("monitor-created").sequence, 3);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE audit_event='monitor.create'").get().total, 1);
assert.equal(db.prepare(`
  INSERT INTO platform_monitors
    (project_id,id,name,type,resource_type,resource_id,metric,comparator,threshold,
     window_seconds,cooldown_seconds,rules,created_at,updated_at)
  VALUES (?1,?2,'Again','usage','project',?1,'network.requests','lessThan',1,60,300,'[]',?3,?3)
  ON CONFLICT (project_id,id) DO NOTHING
  RETURNING id
`).get(project, "monitor-created", later), undefined);
pass("monitor create, audit and duplicate");

// 11. Monitor update: partial fields keep the rest, search follows the name, audit written.
db.prepare(`
  UPDATE platform_monitors SET name=?,enabled=?,severity=?,updated_at=?
  WHERE project_id=? AND id=? RETURNING id
`).get("Renamed monitor", 1, "critical", later, project, "monitor-created");
assert.deepEqual(
  { ...db.prepare("SELECT name,enabled,severity,metric,window_seconds FROM platform_monitors WHERE id='monitor-created'").get() },
  { name: "Renamed monitor", enabled: 1, severity: "critical", metric: "network.requests", window_seconds: 600 },
);
assert.deepEqual(
  db.prepare("SELECT id FROM platform_monitors WHERE project_id=? AND rowid IN (SELECT rowid FROM platform_monitor_search WHERE platform_monitor_search MATCH ?)")
    .all(project, '"Renamed"').map((row) => row.id),
  ["monitor-created"],
);
pass("monitor update keeps untouched fields and refreshes search");

// 12. Monitor delete resolves its firing alert, keeps the history, and audits.
const deleteMonitor = (monitorId) => {
  const now = "2026-03-04T00:00:00.000+00:00";
  const payload = JSON.stringify({ $id: monitorId });
  db.prepare("UPDATE platform_monitor_alerts SET status='resolved',resolved_at=?,updated_at=? WHERE project_id=? AND monitor_id=? AND status='firing'")
    .run(now, now, project, monitorId);
  const deleted = db.prepare("DELETE FROM platform_monitors WHERE project_id=? AND id=? RETURNING id").get(project, monitorId);
  if (!deleted) return false;
  db.prepare(`
    INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
    SELECT ?,?,'','monitor.delete','monitor/'||?,?,? WHERE changes()=1
  `).run(project, "", monitorId, payload, now);
  return true;
};
assert.equal(deleteMonitor("monitor-b"), true);
assert.equal(db.prepare("SELECT id FROM platform_monitors WHERE id='monitor-b'").get(), undefined);
assert.equal(db.prepare("SELECT status,resolved_at FROM platform_monitor_alerts WHERE id='alert-resolved'").get().resolved_at, later);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE audit_event='monitor.delete'").get().total, 1);
pass("monitor delete resolves alerts and keeps history");

// 13. A deleted monitor is a 404, and a foreign project still never sees it.
assert.equal(db.prepare("SELECT id FROM platform_monitors WHERE project_id=? AND id=?").get(project, "monitor-b"), undefined);
assert.equal(db.prepare("SELECT id FROM platform_monitors WHERE project_id=? AND id=?").get(other, "monitor-a"), undefined);
pass("deleted and foreign monitors stay not found");

// 14. Probe monitor create keeps its target and settings, and the list filters by type.
const insertProbe = db.prepare(`
  INSERT INTO platform_monitors
    (project_id,id,name,type,resource_type,resource_id,metric,comparator,threshold,
     window_seconds,interval_seconds,timeout_seconds,cooldown_seconds,rules,url,http_method,
     headers,body,status_codes,certificate_days,created_at,updated_at)
  VALUES (?1,?2,?3,'http','project',?1,'','',0,0,60,10,3600,'[]',
          'https://example.test/health','GET','{"accept":"application/json"}','','[200,204]',14,?4,?4)
  RETURNING id,type,url,http_method,status_codes
`);
const probe = insertProbe.get(project, "monitor-http", "Checkout health", stamp);
assert.deepEqual({ ...probe }, {
  id: "monitor-http",
  type: "http",
  url: "https://example.test/health",
  http_method: "GET",
  status_codes: "[200,204]",
});
assert.deepEqual(
  db.prepare("SELECT id FROM platform_monitors WHERE project_id=? AND type=?").all(project, "http").map((row) => row.id),
  ["monitor-http"],
);
pass("probe monitor create and type filter");

// 15. Probe update changes only the settings passed; the target stays.
db.prepare("UPDATE platform_monitors SET interval_seconds=?,timeout_seconds=?,updated_at=? WHERE project_id=? AND id=?")
  .run(120, 20, later, project, "monitor-http");
assert.deepEqual(
  { ...db.prepare("SELECT url,http_method,interval_seconds,timeout_seconds,certificate_days FROM platform_monitors WHERE id='monitor-http'").get() },
  { url: "https://example.test/health", http_method: "GET", interval_seconds: 120, timeout_seconds: 20, certificate_days: 14 },
);
pass("probe monitor update keeps its target");

// 16. The schema refuses unknown types, invalid ports and non-reference comparators.
assert.throws(() => db.prepare(`
  INSERT INTO platform_monitors(project_id,id,name,type,resource_type,resource_id,rules,created_at,updated_at)
  VALUES (?,'bad-type','Bad','unknown','project',?,'[]',?,?)
`).run(project, project, stamp, stamp));
assert.throws(() => db.prepare(`
  INSERT INTO platform_monitors(project_id,id,name,type,resource_type,resource_id,host,port,rules,created_at,updated_at)
  VALUES (?,'bad-port','Bad','tcp','project',?,'example.test',70000,'[]',?,?)
`).run(project, project, stamp, stamp));
assert.throws(() => db.prepare(`
  INSERT INTO platform_monitors(project_id,id,name,type,resource_type,resource_id,metric,comparator,rules,created_at,updated_at)
  VALUES (?,'bad-rule','Bad','usage','project',?,'network.outbound','between','[]',?,?)
`).run(project, project, stamp, stamp));
pass("monitor schema validation");

// 17. Probe delete audits and removes the monitor.
db.prepare("DELETE FROM platform_monitors WHERE project_id=? AND id=?").run(project, "monitor-http");
db.prepare(`
  INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
  SELECT ?,?,'','monitor.delete','monitor/'||?,?,? WHERE changes()=1
`).run(project, "", "monitor-http", JSON.stringify({ $id: "monitor-http" }), later);
assert.equal(db.prepare("SELECT id FROM platform_monitors WHERE id='monitor-http'").get(), undefined);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE audit_event='monitor.delete'").get().total, 2);
pass("probe monitor delete");

// 18. A scheduled run claims only due monitors, oldest-evaluated first, and a
//     check with no reading is not a breach.
const scheduleBase = Date.parse("2026-03-05T00:00:00.000Z");
const isoMs = (ms) => new Date(ms).toISOString();
const EVALUATE_BATCH = 8;
const EVALUATE_CANDIDATES = 32;
const USAGE_INTERVAL_MS = 60_000;
const MIN_INTERVAL_MS = 30_000;
const MAX_INTERVAL_MS = 86_400_000;
const USAGE_LAG_MS = 120_000;
const GAUGE_MAX_AGE_MS = 86_400_000;

const pauseAll = () => db.prepare("UPDATE platform_monitors SET enabled=0").run();

// Mirrors `MonitorDraft::insert`: every column the evaluator reads, with the
// reference defaults for the ones a scenario does not name.
const insertScheduled = (overrides = {}) => {
  const row = {
    project_id: project,
    id: "monitor-sched",
    name: "Scheduled check",
    team_id: "",
    type: "http",
    resource_type: "project",
    resource_id: project,
    metric: "",
    comparator: "",
    threshold: 0,
    window_seconds: 0,
    interval_seconds: 60,
    timeout_seconds: 10,
    cooldown_seconds: 300,
    notify: '["owner"]',
    severity: "warning",
    enabled: 1,
    status: "ok",
    value: null,
    alert_id: "",
    evaluated_at: null,
    triggered_at: null,
    rules: "[]",
    url: "https://example.test/health",
    http_method: "GET",
    headers: "{}",
    body: "",
    status_codes: "[200]",
    certificate_days: 14,
    domain: "",
    record: "A",
    resolver: "",
    answer: "",
    host: "",
    port: 0,
    tls_mode: "",
    result: null,
    latency: null,
    code: null,
    certificate_expires_at: null,
    created_at: stamp,
    updated_at: stamp,
    ...overrides,
  };
  const columns = Object.keys(row);
  db.prepare(`INSERT INTO platform_monitors (${columns.join(",")}) VALUES (${columns.map((_, index) => `?${index + 1}`).join(",")})`)
    .run(...columns.map((column) => row[column]));
  return db.prepare("SELECT * FROM platform_monitors WHERE project_id=? AND id=?").get(row.project_id, row.id);
};

const dueInterval = (monitor) => monitor.type === "usage"
  ? USAGE_INTERVAL_MS
  : Math.min(Math.max(monitor.interval_seconds * 1000, MIN_INTERVAL_MS), MAX_INTERVAL_MS);

const isDue = (monitor, now) => {
  const at = monitor.evaluated_at == null ? null : Date.parse(monitor.evaluated_at);
  return at === null || Number.isNaN(at) || now - at >= dueInterval(monitor);
};

const dueCandidates = (now) => db.prepare(`
  SELECT * FROM platform_monitors
  WHERE enabled=1 AND (evaluated_at IS NULL OR evaluated_at <= ?)
  ORDER BY coalesce(evaluated_at,''), sequence, project_id, id LIMIT ?
`).all(isoMs(now - MIN_INTERVAL_MS), EVALUATE_CANDIDATES);

const claimMonitor = (candidate, claim) => db.prepare(`
  UPDATE platform_monitors SET evaluated_at=?
  WHERE project_id=? AND id=? AND enabled=1 AND evaluated_at IS ?
  RETURNING *
`).get(claim, candidate.project_id, candidate.id, candidate.evaluated_at) ?? null;

const compare = (comparator, value, threshold) => ({
  greaterThan: value > threshold,
  greaterThanEqual: value >= threshold,
  lessThan: value < threshold,
  lessThanEqual: value <= threshold,
})[comparator] ?? false;

const worse = (comparator, value, peak) => comparator === "lessThan" || comparator === "lessThanEqual"
  ? value < peak
  : value > peak;

const metricKind = (metric) =>
  ["realtime.connections", "users.mau", "databases.storage", "storage", "files.storage"].includes(metric)
    ? "gauge"
    : metric === "users" ? "growth" : "counter";

const latestGauge = (monitor, at, floor) => monitor.resource_type === "project"
  ? db.prepare(`
      SELECT value,time_ms FROM platform_monitor_usage_metrics
      WHERE project_id=? AND metric=? AND resource_type IN ('','project')
        AND kind='gauge' AND time_ms<=? AND time_ms>=? ORDER BY time_ms DESC LIMIT 1
    `).get(monitor.project_id, monitor.metric, at, floor)
  : db.prepare(`
      SELECT value,time_ms FROM platform_monitor_usage_metrics
      WHERE project_id=? AND metric=? AND resource_type=? AND resource_id=?
        AND kind='gauge' AND time_ms<=? AND time_ms>=? ORDER BY time_ms DESC LIMIT 1
    `).get(monitor.project_id, monitor.metric, monitor.resource_type, monitor.resource_id, at, floor);

function measureUsage(monitor, end) {
  const projectScope = monitor.resource_type === "project";
  const since = end - monitor.window_seconds * 1000;
  const kind = metricKind(monitor.metric);
  if (kind === "counter") {
    const row = projectScope
      ? db.prepare(`
          SELECT sum(value) AS total,count(*) AS samples FROM platform_monitor_usage_metrics
          WHERE project_id=? AND metric=? AND resource_type IN ('','project')
            AND kind='counter' AND time_ms>=? AND time_ms<?
        `).get(monitor.project_id, monitor.metric, since, end)
      : db.prepare(`
          SELECT sum(value) AS total,count(*) AS samples FROM platform_monitor_usage_metrics
          WHERE project_id=? AND metric=? AND resource_type=? AND resource_id=?
            AND kind='counter' AND time_ms>=? AND time_ms<?
        `).get(monitor.project_id, monitor.metric, monitor.resource_type, monitor.resource_id, since, end);
    return row.samples > 0 ? Math.max(0, row.total) : null;
  }
  if (kind === "gauge") {
    const latest = latestGauge(monitor, end, end - GAUGE_MAX_AGE_MS);
    return latest ? Math.max(0, latest.value) : null;
  }
  const latest = latestGauge(monitor, end, end - GAUGE_MAX_AGE_MS);
  if (!latest) return null;
  const before = latestGauge(monitor, since, Number.MIN_SAFE_INTEGER);
  return Math.max(0, latest.value - (before?.value ?? 0));
}

const outboxEvent = (projectId, event, payload, at) => db.prepare(`
  INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
  VALUES (?,'',?,'','',?,?)
`).run(projectId, event, payload, at);

const findOpenAlert = (monitor) => {
  if (monitor.alert_id) {
    const alert = db.prepare("SELECT * FROM platform_monitor_alerts WHERE project_id=? AND id=?")
      .get(monitor.project_id, monitor.alert_id);
    if (alert?.status === "firing") return alert;
  }
  return db.prepare(`
    SELECT * FROM platform_monitor_alerts
    WHERE project_id=? AND monitor_id=? AND status='firing'
    ORDER BY sequence DESC LIMIT 1
  `).get(monitor.project_id, monitor.id) ?? null;
};

const updateState = (monitor, claim, status, value, alertId, triggeredAt, check, evaluatedAt) => Boolean(db.prepare(`
  UPDATE platform_monitors
  SET status=?, value=?, evaluated_at=?, alert_id=?, triggered_at=?, result=?, latency=?, code=?
  WHERE project_id=? AND id=? AND enabled=1 AND evaluated_at=?
  RETURNING id
`).get(
  status, value, evaluatedAt, alertId, triggeredAt,
  check?.result ?? null, check?.latency ?? null, check?.code ?? null,
  monitor.project_id, monitor.id, claim,
));

const claimLive = (monitor, claim) => Boolean(db.prepare(`
  SELECT 1 AS present FROM platform_monitors
  WHERE project_id=? AND id=? AND enabled=1 AND evaluated_at=?
`).get(monitor.project_id, monitor.id, claim));

function recordSignal(monitor, now, claim, check) {
  db.prepare(`
    INSERT INTO platform_monitor_probe_signals
      (project_id,monitor_id,checked_at_ms,result,latency_ms,code,certificate_expires_at)
    SELECT ?1,?2,?3,?4,?5,?6,?7
    WHERE EXISTS (SELECT 1 FROM platform_monitors m
                  WHERE m.project_id=?1 AND m.id=?2 AND m.enabled=1 AND m.evaluated_at=?8)
    ON CONFLICT (project_id,monitor_id,checked_at_ms) DO UPDATE SET
      result=excluded.result, latency_ms=excluded.latency_ms, code=excluded.code,
      certificate_expires_at=excluded.certificate_expires_at
  `).run(monitor.project_id, monitor.id, now, check.result, check.latency ?? null, check.code ?? null,
    check.certificateExpiresAt ?? null, claim);
  const retention = Math.max(Math.max(monitor.interval_seconds, 60) * 3_000, 300_000);
  db.prepare(`
    DELETE FROM platform_monitor_probe_signals
    WHERE project_id=? AND monitor_id=? AND checked_at_ms<?
      AND EXISTS (SELECT 1 FROM platform_monitors m
                  WHERE m.project_id=? AND m.id=? AND m.enabled=1 AND m.evaluated_at=?)
  `).run(monitor.project_id, monitor.id, now - retention, monitor.project_id, monitor.id, claim);
}

const continueAlert = (monitor, claim, evaluatedAt, alert, value, check) => {
  const peak = value !== null && worse(monitor.comparator, value, alert.peak) ? value : alert.peak;
  const nextValue = value ?? alert.value;
  const updated = db.prepare(`
    UPDATE platform_monitor_alerts
    SET value=?, peak=?, result=coalesce(?,result), updated_at=?
    WHERE project_id=? AND id=? AND status='firing'
      AND EXISTS (SELECT 1 FROM platform_monitors m
                  WHERE m.project_id=? AND m.id=? AND m.enabled=1 AND m.evaluated_at=?)
    RETURNING id
  `).get(nextValue, peak, check?.result ?? null, evaluatedAt,
    monitor.project_id, alert.id, monitor.project_id, monitor.id, claim);
  const state = updateState(monitor, claim, "firing", value, alert.id,
    monitor.triggered_at ?? evaluatedAt, check, evaluatedAt);
  return {
    projectId: monitor.project_id, monitorId: monitor.id, opened: false, resolved: false, failed: false,
    alertId: alert.id, value: nextValue, peak, fenced: Boolean(updated), state,
  };
};

function openAlert(monitor, claim, evaluatedAt, value, check) {
  const base = createHash("md5").update(`${monitor.sequence}:${monitor.evaluated_at ?? monitor.created_at}`).digest("hex");
  const triggered = monitor.triggered_at ?? evaluatedAt;
  for (const id of [base, `${base}-2`]) {
    const inserted = db.prepare(`
      INSERT INTO platform_monitor_alerts
        (project_id,id,monitor_id,name,status,type,resource_type,resource_id,metric,comparator,
         threshold,value,peak,notifications,rules,severity,result,resolved_at,acknowledged_at,
         acknowledged_by,acknowledged_by_name,created_at,updated_at)
      SELECT ?1,?2,?3,?4,'firing',?5,?6,?7,?8,?9,?10,?11,?11,0,?12,?13,?14,
             NULL,NULL,'','',?15,?15
      WHERE EXISTS (SELECT 1 FROM platform_monitors m
                    WHERE m.project_id=?1 AND m.id=?3 AND m.enabled=1 AND m.evaluated_at=?16)
        AND NOT EXISTS (SELECT 1 FROM platform_monitor_alerts a
                        WHERE a.project_id=?1 AND a.monitor_id=?3 AND a.status='firing')
      ON CONFLICT (project_id,id) DO NOTHING
      RETURNING *
    `).get(monitor.project_id, id, monitor.id, monitor.name, monitor.type, monitor.resource_type, monitor.resource_id,
      monitor.metric, monitor.comparator, monitor.threshold, value ?? 0, monitor.rules, monitor.severity,
      check?.result ?? null, evaluatedAt, claim);
    const state = updateState(monitor, claim, "firing", value, id, triggered, check, evaluatedAt);
    if (inserted) {
      outboxEvent(monitor.project_id, `monitors.${monitor.id}.alerts.${id}.firing`,
        JSON.stringify({ $id: id, status: "firing", monitorId: monitor.id }), evaluatedAt);
      return { kind: "opened", alert: inserted, state };
    }
    const existing = findOpenAlert(monitor);
    if (existing) return { kind: "existing", alert: existing, state };
  }
  return { kind: "none" };
}

function resolveAlert(monitor, claim, evaluatedAt, value, check) {
  const alert = findOpenAlert(monitor);
  if (!alert) {
    const state = updateState(monitor, claim, "ok", value, "", monitor.triggered_at, check, evaluatedAt);
    return { projectId: monitor.project_id, monitorId: monitor.id, opened: false, resolved: false, failed: false, state };
  }
  const resolved = db.prepare(`
    UPDATE platform_monitor_alerts SET status='resolved', resolved_at=?, updated_at=?
    WHERE project_id=? AND id=? AND status='firing'
      AND EXISTS (SELECT 1 FROM platform_monitors m
                  WHERE m.project_id=? AND m.id=? AND m.enabled=1 AND m.evaluated_at=?)
    RETURNING id
  `).get(evaluatedAt, evaluatedAt, monitor.project_id, alert.id, monitor.project_id, monitor.id, claim);
  if (resolved) {
    outboxEvent(monitor.project_id, `monitors.${monitor.id}.alerts.${alert.id}.resolved`,
      JSON.stringify({ $id: alert.id, status: "resolved" }), evaluatedAt);
  }
  const state = updateState(monitor, claim, "ok", value, "", monitor.triggered_at, check, evaluatedAt);
  return {
    projectId: monitor.project_id, monitorId: monitor.id, opened: false, resolved: Boolean(resolved), failed: false, state,
  };
}

function transition(monitor, claim, evaluatedAt, matches, value, check) {
  if (matches) {
    const open = findOpenAlert(monitor);
    if (open) return continueAlert(monitor, claim, evaluatedAt, open, value, check);
    const opening = openAlert(monitor, claim, evaluatedAt, value, check);
    if (opening.kind === "opened") {
      return {
        projectId: monitor.project_id, monitorId: monitor.id, opened: true, resolved: false, failed: false,
        alertId: opening.alert.id, state: opening.state,
      };
    }
    if (opening.kind === "existing") return continueAlert(monitor, claim, evaluatedAt, opening.alert, value, check);
    return {
      projectId: monitor.project_id, monitorId: monitor.id, opened: false, resolved: false,
      failed: claimLive(monitor, claim), dropped: !claimLive(monitor, claim),
    };
  }
  if (monitor.status === "firing" || monitor.alert_id) return resolveAlert(monitor, claim, evaluatedAt, value, check);
  const state = updateState(monitor, claim, "ok", value, "", monitor.triggered_at, check, evaluatedAt);
  return { projectId: monitor.project_id, monitorId: monitor.id, opened: false, resolved: false, failed: false, state };
}

function evaluateMonitor(monitor, now, claim, check) {
  const evaluatedAt = isoMs(now);
  if (monitor.type === "usage") {
    const value = measureUsage(monitor, now - USAGE_LAG_MS);
    if (value === null) {
      db.prepare(`
        UPDATE platform_monitors SET value=NULL
        WHERE project_id=? AND id=? AND enabled=1 AND evaluated_at=?
      `).run(monitor.project_id, monitor.id, claim);
      return {
        projectId: monitor.project_id, monitorId: monitor.id, opened: false, resolved: false, failed: false, value: null,
      };
    }
    return { ...transition(monitor, claim, evaluatedAt, compare(monitor.comparator, value, monitor.threshold), value, null), value };
  }
  const probe = check ?? { result: "ok", latency: 0, code: null };
  recordSignal(monitor, now, claim, probe);
  return transition(monitor, claim, evaluatedAt, probe.result !== "ok", null, probe);
}

function scheduledRun(now, { budget = EVALUATE_BATCH, probes = {} } = {}) {
  const claim = isoMs(now);
  const outcomes = [];
  let evaluated = 0;
  for (const candidate of dueCandidates(now)) {
    if (evaluated >= budget) break;
    if (!isDue(candidate, now)) continue;
    const monitor = claimMonitor(candidate, claim);
    if (!monitor) continue;
    evaluated += 1;
    outcomes.push(evaluateMonitor(monitor, now, claim, probes[monitor.id]));
  }
  return outcomes;
}

pauseAll();
insertScheduled({ id: "monitor-fresh", evaluated_at: isoMs(scheduleBase - 1_000) });
insertScheduled({ id: "monitor-old", evaluated_at: isoMs(scheduleBase - 3_600_000) });
insertScheduled({ id: "monitor-never" });
assert.deepEqual(dueCandidates(scheduleBase).map((row) => row.id), ["monitor-never", "monitor-old"]);
const dueRun = scheduledRun(scheduleBase);
assert.deepEqual(dueRun.map((outcome) => outcome.monitorId), ["monitor-never", "monitor-old"]);
assert.deepEqual(
  { ...db.prepare("SELECT status,result FROM platform_monitors WHERE id='monitor-old'").get() },
  { status: "ok", result: "ok" },
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id IN ('monitor-old','monitor-never')").get().total, 0);
assert.deepEqual(
  db.prepare("SELECT monitor_id,result FROM platform_monitor_probe_signals ORDER BY monitor_id").all()
    .map((row) => [row.monitor_id, row.result]),
  [["monitor-never", "ok"], ["monitor-old", "ok"]],
);
assert.equal(db.prepare("SELECT evaluated_at FROM platform_monitors WHERE id='monitor-fresh'").get().evaluated_at, isoMs(scheduleBase - 1_000));
pass("scheduled evaluator claims only due monitors, oldest first");

// 19. The per-run batch resumes with the monitors it did not reach.
pauseAll();
insertScheduled({ id: "monitor-limit-a", evaluated_at: isoMs(scheduleBase - 130_000) });
insertScheduled({ id: "monitor-limit-b", evaluated_at: isoMs(scheduleBase - 125_000) });
insertScheduled({ id: "monitor-limit-c", evaluated_at: isoMs(scheduleBase - 120_000) });
assert.deepEqual(scheduledRun(scheduleBase, { budget: 1 }).map((outcome) => outcome.monitorId), ["monitor-limit-a"]);
assert.deepEqual(scheduledRun(scheduleBase, { budget: 1 }).map((outcome) => outcome.monitorId), ["monitor-limit-b"]);
assert.deepEqual(scheduledRun(scheduleBase, { budget: 1 }).map((outcome) => outcome.monitorId), ["monitor-limit-c"]);
assert.deepEqual(scheduledRun(scheduleBase, { budget: 1 }), []);
pass("scheduled evaluator resumes with the next due monitor");

// 20. A paused monitor is never claimed, and a pause that lands while its
//     check runs fences every write the evaluation would make.
pauseAll();
insertScheduled({ id: "monitor-paused", enabled: 0, evaluated_at: isoMs(scheduleBase - 3_600_000) });
assert.deepEqual(dueCandidates(scheduleBase), []);
assert.deepEqual(scheduledRun(scheduleBase), []);
assert.deepEqual(
  { ...db.prepare("SELECT status,result,evaluated_at FROM platform_monitors WHERE id='monitor-paused'").get() },
  { status: "ok", result: null, evaluated_at: isoMs(scheduleBase - 3_600_000) },
);

const midflight = insertScheduled({ id: "monitor-paused-midflight", evaluated_at: isoMs(scheduleBase - 3_600_000) });
const midflightClaim = isoMs(scheduleBase);
const claimedMidflight = claimMonitor(midflight, midflightClaim);
assert.equal(claimedMidflight.evaluated_at, midflightClaim);
db.prepare("UPDATE platform_monitors SET enabled=0 WHERE project_id=? AND id=?").run(project, "monitor-paused-midflight");
const dropped = evaluateMonitor(claimedMidflight, scheduleBase, midflightClaim,
  { result: "status_mismatch", latency: 12, code: 503 });
assert.equal(dropped.failed, false);
assert.equal(dropped.opened, false);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-paused-midflight'").get().total, 0);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_probe_signals WHERE monitor_id='monitor-paused-midflight'").get().total, 0);
assert.deepEqual(
  { ...db.prepare("SELECT status,result FROM platform_monitors WHERE id='monitor-paused-midflight'").get() },
  { status: "ok", result: null },
);
pass("paused monitors are not claimed and a mid-check pause drops every write");

// 21. The claim is a lease: a second run cannot take it before the cadence,
//     it expires exactly when the monitor is due again, and a write fenced on
//     the expired lease is refused.
pauseAll();
const leased = insertScheduled({ id: "monitor-lease", evaluated_at: isoMs(scheduleBase - 3_600_000) });
const lease = isoMs(scheduleBase);
const claimedLease = claimMonitor(leased, lease);
assert.equal(claimedLease.evaluated_at, lease);
assert.equal(isDue(claimedLease, scheduleBase + 1_000), false);
// The cadence keeps the next run from selecting it, and a concurrent run that
// read the old row loses the compare-and-swap.
assert.deepEqual(scheduledRun(scheduleBase + 1_000), []);
assert.equal(claimMonitor(leased, isoMs(scheduleBase + 1_000)), null);
assert.equal(isDue(claimedLease, scheduleBase + 60_000), true);
const reclaimed = scheduledRun(scheduleBase + 60_000);
assert.deepEqual(reclaimed.map((outcome) => outcome.monitorId), ["monitor-lease"]);
assert.equal(db.prepare("SELECT evaluated_at FROM platform_monitors WHERE id='monitor-lease'").get().evaluated_at, isoMs(scheduleBase + 60_000));
assert.equal(db.prepare(`
  UPDATE platform_monitors SET status='firing'
  WHERE project_id=? AND id=? AND enabled=1 AND evaluated_at=? RETURNING id
`).get(project, "monitor-lease", lease), undefined);
assert.equal(db.prepare("SELECT status FROM platform_monitors WHERE id='monitor-lease'").get().status, "ok");
pass("claim is a lease: a second run waits for the cadence and a stale write is refused");

// 22. A failing probe opens one alert and fires one event; replaying the same
//     lease folds the reading into that alert without a second open.
pauseAll();
const httpMonitor = insertScheduled({ id: "monitor-http-sched", evaluated_at: isoMs(scheduleBase - 3_600_000) });
const failureRun = scheduledRun(scheduleBase, {
  probes: { "monitor-http-sched": { result: "status_mismatch", latency: 42, code: 503 } },
});
assert.equal(failureRun.length, 1);
assert.equal(failureRun[0].opened, true);
const httpAlert = failureRun[0].alertId;
assert.deepEqual(
  { ...db.prepare("SELECT status,result,value,peak FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(project, httpAlert) },
  { status: "firing", result: "status_mismatch", value: 0, peak: 0 },
);
assert.deepEqual(
  { ...db.prepare("SELECT status,result,latency,code FROM platform_monitors WHERE id='monitor-http-sched'").get() },
  { status: "firing", result: "status_mismatch", latency: 42, code: 503 },
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitors WHERE id='monitor-http-sched'").get().total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-http-sched.%firing'").get().total, 1);
assert.deepEqual(
  { ...db.prepare("SELECT result,latency_ms,code FROM platform_monitor_probe_signals WHERE monitor_id='monitor-http-sched'").get() },
  { result: "status_mismatch", latency_ms: 42, code: 503 },
);
const replayMonitor = db.prepare("SELECT * FROM platform_monitors WHERE id='monitor-http-sched'").get();
const replay = evaluateMonitor(replayMonitor, scheduleBase, isoMs(scheduleBase),
  { result: "status_mismatch", latency: 50, code: 503 });
assert.equal(replay.opened, false);
assert.equal(replay.alertId, httpAlert);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-http-sched'").get().total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-http-sched.%firing'").get().total, 1);
pass("a failing probe opens one alert and a replay opens none");

// 23. A derived alert ID that already belongs to a resolved alert falls back
//     to the reference's suffixed ID instead of losing the firing.
const colliding = insertScheduled({ id: "monitor-collision", evaluated_at: isoMs(scheduleBase - 3_600_000) });
const collisionClaim = isoMs(scheduleBase);
const collisionId = createHash("md5").update(`${colliding.sequence}:${collisionClaim}`).digest("hex");
insertAlert.run(project, collisionId, "monitor-collision", "Scheduled check", "resolved", "project", project,
  "", "", 0, 1, 1, 0, "[]", "warning", later, stamp, later);
const collisionRun = scheduledRun(scheduleBase, {
  probes: { "monitor-collision": { result: "status_mismatch", latency: 7, code: 500 } },
});
assert.equal(collisionRun.length, 1);
assert.equal(collisionRun[0].alertId, `${collisionId}-2`);
assert.equal(db.prepare("SELECT status FROM platform_monitor_alerts WHERE id=?").get(collisionId).status, "resolved");
assert.equal(db.prepare("SELECT status FROM platform_monitor_alerts WHERE id=?").get(`${collisionId}-2`).status, "firing");
pass("an alert ID collision falls back to the suffixed ID");

// 24. Recovery resolves the open alert, fires one event, and keeps the history.
const recoveryRun = scheduledRun(scheduleBase + 60_000, {
  probes: { "monitor-http-sched": { result: "ok", latency: 12, code: 200 } },
});
const recovered = recoveryRun.find((outcome) => outcome.monitorId === "monitor-http-sched");
assert.equal(recovered.resolved, true);
assert.deepEqual(
  { ...db.prepare("SELECT status,resolved_at FROM platform_monitor_alerts WHERE id=?").get(httpAlert) },
  { status: "resolved", resolved_at: isoMs(scheduleBase + 60_000) },
);
assert.deepEqual(
  { ...db.prepare("SELECT status,alert_id,result,latency,code FROM platform_monitors WHERE id='monitor-http-sched'").get() },
  { status: "ok", alert_id: "", result: "ok", latency: 12, code: 200 },
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-http-sched.%resolved'").get().total, 1);
assert.deepEqual(
  scheduledRun(scheduleBase + 120_000, {
    probes: { "monitor-http-sched": { result: "ok", latency: 11, code: 200 } },
  }).filter((outcome) => outcome.monitorId === "monitor-http-sched" && outcome.resolved),
  [],
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-http-sched.%resolved'").get().total, 1);
pass("recovery resolves the alert once and keeps the history");

// 25. A usage monitor compares the readings in its window: a counter is summed,
//     a window with no rows is not a recovery, and raising the threshold resolves.
pauseAll();
const usageEnd = scheduleBase + 1_200_000;
insertScheduled({
  id: "monitor-usage-sched",
  type: "usage",
  metric: "network.requests",
  comparator: "greaterThan",
  threshold: 100,
  window_seconds: 3_600,
  interval_seconds: 0,
  timeout_seconds: 0,
  url: "",
  http_method: "",
  status_codes: "[]",
  evaluated_at: isoMs(usageEnd - 3_600_000),
});
metric(project, "network.requests", "", "", "counter", usageEnd - USAGE_LAG_MS - 600_000, 150);
metric(project, "network.requests", "", "", "counter", usageEnd - USAGE_LAG_MS - 300_000, 50);
metric(project, "network.requests", "", "", "counter", usageEnd - 7_200_000, 999);
const usageOpen = scheduledRun(usageEnd);
assert.equal(usageOpen.length, 1);
assert.equal(usageOpen[0].value, 200);
assert.equal(usageOpen[0].opened, true);
const usageAlert = usageOpen[0].alertId;
assert.deepEqual(
  { ...db.prepare("SELECT status,value FROM platform_monitors WHERE id='monitor-usage-sched'").get() },
  { status: "firing", value: 200 },
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-usage-sched'").get().total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-usage-sched.%firing'").get().total, 1);

const usageRerun = scheduledRun(usageEnd + 60_000);
assert.equal(usageRerun[0].opened, false);
assert.equal(usageRerun[0].alertId, usageAlert);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-usage-sched'").get().total, 1);

db.prepare("DELETE FROM platform_monitor_usage_metrics WHERE project_id=? AND metric='network.requests'").run(project);
const noReading = scheduledRun(usageEnd + 120_000);
assert.equal(noReading[0].value, null);
assert.deepEqual(
  { ...db.prepare("SELECT status,value FROM platform_monitors WHERE id='monitor-usage-sched'").get() },
  { status: "firing", value: null },
);
assert.equal(db.prepare("SELECT status FROM platform_monitor_alerts WHERE id=?").get(usageAlert).status, "firing");

metric(project, "network.requests", "", "", "counter", usageEnd + 180_000 - USAGE_LAG_MS - 60_000, 200);
db.prepare("UPDATE platform_monitors SET threshold=1000 WHERE project_id=? AND id=?").run(project, "monitor-usage-sched");
const usageResolved = scheduledRun(usageEnd + 180_000);
assert.equal(usageResolved[0].resolved, true);
assert.deepEqual(
  { ...db.prepare("SELECT status,resolved_at FROM platform_monitor_alerts WHERE id=?").get(usageAlert) },
  { status: "resolved", resolved_at: isoMs(usageEnd + 180_000) },
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-usage-sched.%resolved'").get().total, 1);
pass("usage threshold opens, ignores an empty window, and resolves");

// 26. A run is global but every read and write is project-scoped: two projects
//     may use the same monitor ID and even derive the same alert ID.
pauseAll();
const sharedEnd = scheduleBase + 2_400_000;
const sharedOptions = {
  id: "monitor-shared",
  sequence: 777,
  type: "usage",
  metric: "messages.sent",
  comparator: "greaterThan",
  threshold: 100,
  window_seconds: 3_600,
  interval_seconds: 0,
  timeout_seconds: 0,
  url: "",
  http_method: "",
  status_codes: "[]",
  evaluated_at: isoMs(sharedEnd - 3_600_000),
};
insertScheduled({ ...sharedOptions, project_id: project, resource_id: project });
insertScheduled({ ...sharedOptions, project_id: other, resource_id: other });
metric(project, "messages.sent", "", "", "counter", sharedEnd - USAGE_LAG_MS - 60_000, 500);
metric(other, "messages.sent", "", "", "counter", sharedEnd - USAGE_LAG_MS - 60_000, 9_000);
const sharedRun = scheduledRun(sharedEnd);
assert.equal(sharedRun.length, 2);
const mine = sharedRun.find((outcome) => outcome.projectId === project);
const theirs = sharedRun.find((outcome) => outcome.projectId === other);
assert.equal(mine.value, 500);
assert.equal(theirs.value, 9_000);
assert.equal(mine.alertId, theirs.alertId);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(project, mine.alertId).total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(other, theirs.alertId).total, 1);
assert.equal(db.prepare("SELECT value FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(project, mine.alertId).value, 500);
assert.equal(db.prepare("SELECT value FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(other, theirs.alertId).value, 9_000);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_usage_metrics WHERE project_id=? AND metric='messages.sent'").get(project).total, 1);
pass("evaluation is project-scoped even with colliding monitor and alert IDs");

// 27. Recording a check prunes the monitor's older readings, so the signal
//     table grows with the monitors rather than with time.
pauseAll();
const retained = insertScheduled({ id: "monitor-retention", evaluated_at: isoMs(scheduleBase - 3_600_000) });
db.prepare(`
  INSERT INTO platform_monitor_probe_signals(project_id,monitor_id,checked_at_ms,result,latency_ms,code)
  VALUES (?,?,?,?,?,?)
`).run(project, "monitor-retention", scheduleBase - 3_600_000, "ok", 5, 200);
scheduledRun(scheduleBase, {
  probes: { "monitor-retention": { result: "ok", latency: 4, code: 200 } },
});
assert.deepEqual(
  db.prepare("SELECT checked_at_ms FROM platform_monitor_probe_signals WHERE monitor_id='monitor-retention' ORDER BY checked_at_ms").all()
    .map((row) => row.checked_at_ms),
  [scheduleBase],
);
pass("probe readings are pruned to the monitor's retention window");

console.log(`alerts-proof: ${passed.length} scenarios passed`);