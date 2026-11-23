SELECT d.id,d.resource_kind,d.status,r.active_deployment_id,
       (p.asset_set IS NOT NULL) AS has_site_publication,
       (w.digest IS NOT NULL) AS has_worker_bundle,
       (b.lease IS NOT NULL) AS has_build_intent
FROM platform_compute_deployments d
JOIN platform_compute_resources r ON (r.project_id,r.kind,r.id,r.source_sequence)=
        (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
LEFT JOIN platform_site_publications p ON (p.project_id,p.deployment_id)=(d.project_id,d.id)
LEFT JOIN platform_compute_worker_bundles w ON (w.project_id,w.deployment_id)=(d.project_id,d.id)
LEFT JOIN platform_compute_build_intents b ON (b.project_id,b.deployment_id)=(d.project_id,d.id)
WHERE d.project_id='parity-compute-a' AND d.id IN ('native-function-a','native-site-a')
ORDER BY d.id;

SELECT domain,json_extract(document,'$.deploymentId') AS deployment_id
FROM platform_proxy_rules
WHERE project_id='parity-compute-a' AND id IN ('activate-default','activate-site','activate-main')
ORDER BY domain;

SELECT event,count(*) AS emitted
FROM platform_outbox
WHERE project_id='parity-compute-a' AND event IN (
    'functions.shared-job.deployments.native-function-a.update',
    'sites.shared-site.deployments.native-site-a.update'
)
GROUP BY event
ORDER BY event;
