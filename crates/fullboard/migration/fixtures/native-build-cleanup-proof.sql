-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT o.project_id,o.deployment_id,o.deployment_sequence,o.bucket,o.object_key,o.published,
       d.status AS owner_status,o.digest
FROM platform_compute_build_objects o
LEFT JOIN platform_compute_deployments d
  ON (d.project_id,d.id,d.source_sequence)=(o.project_id,o.deployment_id,o.deployment_sequence)
WHERE o.project_id='parity-compute-a' AND o.deployment_id IN ('native-function-a','native-site-a')
ORDER BY o.deployment_id,o.deployment_sequence,o.bucket,o.object_key;
