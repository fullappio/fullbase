-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT d.project_id,d.id,d.resource_kind,d.resource_id,d.status,u.source_size,
       u.parts,u.received,count(p.number) AS stored_parts,coalesce(sum(p.size),0) AS stored_bytes,
       count(DISTINCT b.deployment_id) AS build_intents
FROM platform_compute_deployments d
JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
LEFT JOIN platform_compute_upload_parts p ON (p.project_id,p.deployment_id)=(d.project_id,d.id)
LEFT JOIN platform_compute_build_intents b ON (b.project_id,b.deployment_id)=(d.project_id,d.id)
WHERE d.id IN ('source-complete-a','source-pending-a','source-site-a')
GROUP BY d.project_id,d.id
ORDER BY d.project_id,d.id;

SELECT project_id,event,count(*) AS emitted
FROM platform_outbox
WHERE event IN ('functions.shared-job.deployments.source-complete-a.create',
                'functions.shared-job.deployments.source-pending-a.create',
                'sites.shared-site.deployments.source-site-a.create')
GROUP BY project_id,event
ORDER BY project_id,event;

SELECT p.project_id,p.deployment_id,p.number,p.size,p.sha256,p.object_key
FROM platform_compute_upload_parts p
WHERE p.deployment_id IN ('source-complete-a','source-pending-a','source-site-a')
ORDER BY p.project_id,p.deployment_id,p.number;
