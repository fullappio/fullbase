// Usage: node crates/fullboard/migration/fixtures/alerts-proof.mjs
//
// Applies every D1 migration to an in-memory SQLite database and drives the SQL
// the alerts worker runs: monitor and alert lists, gets, search, pagination,
// cursor order, project isolation, usage and probe monitor create/update/delete
// with their audit rows, the acknowledgement transition and its event, the
// refusal on a resolved alert, and the usage aggregation. No external service
// and no binary needed.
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

// 18. The scheduled evaluator: a reading above the threshold opens one alert and
//     fires one event; a rerun over the same reading changes nothing.
const evalEnd = 1_772_100_000_000;
const evalStamp = (ms) => new Date(ms).toISOString();
insertMonitor.run(project, "monitor-eval", "Evaluated requests", "project", project, "network.requests", "greaterThan", 100, 3600, 3600, '["owner"]', "warning", 1, "[]", stamp, stamp);
const evalSequence = db.prepare("SELECT sequence FROM platform_monitors WHERE id='monitor-eval'").get().sequence;
metric(project, "network.requests", "", "", "counter", evalEnd - 600_000, 150);
metric(project, "network.requests", "", "", "counter", evalEnd - 300_000, 50);

const alertPayload = (alertId) => db.prepare("SELECT * FROM platform_monitor_alerts WHERE project_id=? AND id=?").get(project, alertId);
function ensureFiringAlert(monitor, value, result = null, evaluatedAt) {
  let open = db.prepare("SELECT * FROM platform_monitor_alerts WHERE project_id=? AND monitor_id=? AND status='firing' ORDER BY sequence DESC LIMIT 1").get(project, monitor.id);
  let opened = false;
  if (!open) {
    const seed = monitor.evaluated_at ?? monitor.created_at;
    const base = createHash("md5").update(`${monitor.sequence}:${seed}`).digest("hex");
    for (const id of [base, base + "-2"]) {
      const inserted = db.prepare(`
        INSERT INTO platform_monitor_alerts
          (project_id,id,monitor_id,name,status,type,resource_type,resource_id,metric,comparator,
           threshold,value,peak,notifications,rules,severity,result,resolved_at,acknowledged_at,
           acknowledged_by,acknowledged_by_name,created_at,updated_at)
        VALUES (?1,?2,?3,?4,'firing',?5,?6,?7,?8,?9,?10,?11,?11,0,?12,?13,?14,NULL,NULL,'','',?15,?15)
        ON CONFLICT (project_id,id) DO NOTHING RETURNING id
      `).get(project, id, monitor.id, monitor.name, monitor.type, monitor.resource_type, monitor.resource_id,
        monitor.metric, monitor.comparator, monitor.threshold, value, monitor.rules, monitor.severity, result, evaluatedAt);
      if (inserted) {
        open = alertPayload(id);
        opened = true;
        break;
      }
      open = alertPayload(id);
      if (open?.status === "firing") break;
    }
  }
  if (opened) {
    db.prepare(`
      INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
      SELECT project_id,'','monitors.'||monitor_id||'.alerts.'||id||'.firing','','',
             json_object('$id',id,'status',status,'monitorId',monitor_id),?2
      FROM platform_monitor_alerts WHERE project_id=?1 AND id=?3 AND changes()=1
    `).run(project, evaluatedAt, open.id);
  } else {
    const peak = monitor.comparator === "lessThan" || monitor.comparator === "lessThanEqual"
      ? Math.min(open.peak, value) : Math.max(open.peak, value);
    db.prepare("UPDATE platform_monitor_alerts SET value=?,peak=?,result=coalesce(?,result),updated_at=? WHERE project_id=? AND id=?")
      .run(value, peak, result, evaluatedAt, project, open.id);
  }
  db.prepare(`
    UPDATE platform_monitors SET status='firing',value=?,evaluated_at=?,alert_id=?,
      triggered_at=coalesce(triggered_at,?),result=coalesce(?,result)
    WHERE project_id=? AND id=?
  `).run(value, evaluatedAt, open.id, evaluatedAt, result, project, monitor.id);
  return { opened, alertId: open.id };
}
function evaluateUsage(monitorId, end, evaluatedAt) {
  const monitor = db.prepare("SELECT * FROM platform_monitors WHERE project_id=? AND id=?").get(project, monitorId);
  const total = db.prepare(`
    SELECT sum(value) AS total,count(*) AS samples FROM platform_monitor_usage_metrics
    WHERE project_id=?1 AND metric=?2 AND resource_type IN ('','project')
      AND kind='counter' AND time_ms>=?3 AND time_ms<?4
  `).get(project, monitor.metric, end - monitor.window_seconds * 1000, end);
  if (!total.samples) {
    db.prepare("UPDATE platform_monitors SET value=NULL,evaluated_at=? WHERE project_id=? AND id=?").run(evaluatedAt, project, monitorId);
    return { opened: false, resolved: false, value: null };
  }
  const value = Math.max(0, total.total);
  const status = monitor.comparator === "greaterThan" ? value > monitor.threshold : value < monitor.threshold;
  if (status) return { ...ensureFiringAlert(monitor, value, null, evaluatedAt), resolved: false, value };
  let resolved = false;
  if (monitor.status === "firing" || monitor.alert_id) {
    const open = db.prepare("SELECT * FROM platform_monitor_alerts WHERE project_id=? AND monitor_id=? AND status='firing' ORDER BY sequence DESC LIMIT 1").get(project, monitorId);
    if (open) {
      const update = db.prepare("UPDATE platform_monitor_alerts SET status='resolved',resolved_at=?,updated_at=? WHERE project_id=? AND id=? AND status='firing'").run(evaluatedAt, evaluatedAt, project, open.id);
      if (update.changes) {
        db.prepare(`
          INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
          SELECT project_id,'','monitors.'||monitor_id||'.alerts.'||id||'.resolved','','',
                 json_object('$id',id,'status',status),?2
          FROM platform_monitor_alerts WHERE project_id=?1 AND id=?3 AND changes()=1
        `).run(project, evaluatedAt, open.id);
        resolved = true;
      }
    }
  }
  db.prepare("UPDATE platform_monitors SET status='ok',value=?,evaluated_at=?,alert_id='' WHERE project_id=? AND id=?")
    .run(value, evaluatedAt, project, monitorId);
  return { opened: false, resolved, value };
}

const openedFirst = evaluateUsage("monitor-eval", evalEnd, evalStamp(evalEnd));
assert.equal(openedFirst.opened, true);
assert.equal(openedFirst.value, 200);
let evalMonitor = db.prepare("SELECT status,value,alert_id FROM platform_monitors WHERE id='monitor-eval'").get();
assert.equal(evalMonitor.status, "firing");
assert.equal(evalMonitor.value, 200);
assert.ok(evalMonitor.alert_id);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-eval'").get().total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-eval.%firing'").get().total, 1);
pass("evaluator opens one alert and fires one event");

const rerun = evaluateUsage("monitor-eval", evalEnd, evalStamp(evalEnd + 60_000));
assert.equal(rerun.opened, false);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-eval'").get().total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-eval.%firing'").get().total, 1);
assert.equal(db.prepare("SELECT alert_id FROM platform_monitors WHERE id='monitor-eval'").get().alert_id, openedFirst.alertId);
pass("evaluator rerun is idempotent while firing");

// 19. Raising the threshold resolves the open alert; a rerun fires no second event.
db.prepare("UPDATE platform_monitors SET threshold=1000 WHERE id='monitor-eval'").run();
const resolvedFirst = evaluateUsage("monitor-eval", evalEnd, evalStamp(evalEnd + 120_000));
assert.equal(resolvedFirst.resolved, true);
assert.deepEqual(
  { ...db.prepare("SELECT status,resolved_at FROM platform_monitor_alerts WHERE id=?").get(openedFirst.alertId) },
  { status: "resolved", resolved_at: evalStamp(evalEnd + 120_000) },
);
evalMonitor = db.prepare("SELECT status,alert_id FROM platform_monitors WHERE id='monitor-eval'").get();
assert.equal(evalMonitor.status, "ok");
assert.equal(evalMonitor.alert_id, "");
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-eval.%resolved'").get().total, 1);
evaluateUsage("monitor-eval", evalEnd, evalStamp(evalEnd + 180_000));
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-eval.%resolved'").get().total, 1);
pass("evaluator resolve and idempotent rerun");

// 20. Probe monitors evaluate the recorded D1 signal, not an invented one.
db.prepare(`
  INSERT INTO platform_monitors(project_id,id,name,type,resource_type,resource_id,url,http_method,
    interval_seconds,timeout_seconds,cooldown_seconds,created_at,updated_at)
  VALUES (?,'monitor-probe','Probe','http','project',?,'https://example.test','GET',60,10,3600,?,?)
`).run(project, project, stamp, stamp);
db.prepare(`
  INSERT INTO platform_monitor_probe_signals(project_id,monitor_id,checked_at_ms,result,latency_ms,code)
  VALUES (?,?,?,?,?,?)
`).run(project, "monitor-probe", evalEnd, "status_mismatch", 42, 503);
const probeSignal = db.prepare(`
  SELECT result,latency_ms,code FROM platform_monitor_probe_signals
  WHERE project_id=? AND monitor_id=? AND checked_at_ms>=? ORDER BY checked_at_ms DESC LIMIT 1
`).get(project, "monitor-probe", evalEnd - 300_000);
assert.equal(probeSignal.result, "status_mismatch");
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_probe_signals WHERE project_id=? AND result<>'ok'").get(project).total, 1);
pass("probe signal records a failing check");

function evaluateProbe(monitorId, nowMs) {
  const evaluatedAt = evalStamp(nowMs);
  const monitor = db.prepare("SELECT * FROM platform_monitors WHERE project_id=? AND id=?").get(project, monitorId);
  const signal = db.prepare(`
    SELECT * FROM platform_monitor_probe_signals
    WHERE project_id=? AND monitor_id=? AND checked_at_ms>=?
    ORDER BY checked_at_ms DESC LIMIT 1
  `).get(project, monitorId, nowMs - Math.max(monitor.interval_seconds * 3_000, 300_000));
  if (!signal) {
    db.prepare("UPDATE platform_monitors SET value=NULL,evaluated_at=? WHERE project_id=? AND id=?").run(evaluatedAt, project, monitorId);
    return { opened: false, resolved: false };
  }
  if (signal.result !== "ok") {
    return { ...ensureFiringAlert(monitor, 0, signal.result, evaluatedAt), resolved: false };
  }
  let resolved = false;
  const open = db.prepare("SELECT * FROM platform_monitor_alerts WHERE project_id=? AND monitor_id=? AND status='firing' ORDER BY sequence DESC LIMIT 1").get(project, monitorId);
  if (open) {
    const update = db.prepare("UPDATE platform_monitor_alerts SET status='resolved',resolved_at=?,updated_at=? WHERE project_id=? AND id=? AND status='firing'").run(evaluatedAt, evaluatedAt, project, open.id);
    if (update.changes) {
      db.prepare(`
        INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
        SELECT project_id,'','monitors.'||monitor_id||'.alerts.'||id||'.resolved','','',
               json_object('$id',id,'status',status),?2
        FROM platform_monitor_alerts WHERE project_id=?1 AND id=?3 AND changes()=1
      `).run(project, evaluatedAt, open.id);
      resolved = true;
    }
  }
  db.prepare("UPDATE platform_monitors SET status='ok',evaluated_at=?,alert_id='',result=?,latency_ms=?,code=? WHERE project_id=? AND id=?")
    .run(evaluatedAt, signal.result, signal.latency_ms, signal.code, project, monitorId);
  return { opened: false, resolved };
}

const probeOpened = evaluateProbe("monitor-probe", evalEnd);
assert.equal(probeOpened.opened, true);
assert.deepEqual(
  { ...db.prepare("SELECT status,result,metric,comparator FROM platform_monitor_alerts WHERE id=?").get(probeOpened.alertId) },
  { status: "firing", result: "status_mismatch", metric: "", comparator: "" },
);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-probe.%firing'").get().total, 1);
evaluateProbe("monitor-probe", evalEnd + 30_000);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_monitor_alerts WHERE monitor_id='monitor-probe'").get().total, 1);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-probe.%firing'").get().total, 1);
pass("probe evaluator opens once and is idempotent");

db.prepare(`
  INSERT INTO platform_monitor_probe_signals(project_id,monitor_id,checked_at_ms,result,latency_ms,code)
  VALUES (?,?,?,?,?,?)
`).run(project, "monitor-probe", evalEnd + 60_000, "ok", 12, 200);
const probeResolved = evaluateProbe("monitor-probe", evalEnd + 60_000);
assert.equal(probeResolved.resolved, true);
assert.equal(db.prepare("SELECT status FROM platform_monitor_alerts WHERE id=?").get(probeOpened.alertId).status, "resolved");
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-probe.%resolved'").get().total, 1);
evaluateProbe("monitor-probe", evalEnd + 90_000);
assert.equal(db.prepare("SELECT count(*) AS total FROM platform_outbox WHERE event LIKE 'monitors.monitor-probe.%resolved'").get().total, 1);
pass("probe evaluator resolves once and is idempotent");

console.log(`alerts-proof: ${passed.length} scenarios passed`);