-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT p.id,p.display_name,json_extract(p.project_metadata,'$.teamId') AS team_id,
       json_extract(p.project_metadata,'$.teamInternalId') AS team_sequence,
       json_extract(p.project_metadata,'$.sourceSequence') AS sequence,
       t.source_sequence AS live_team_sequence
FROM platform_projects p
JOIN platform_teams t ON (t.project_id,t.id)=('console',json_extract(p.project_metadata,'$.teamId'))
WHERE p.id LIKE 'parity-catalog-%'
ORDER BY CAST(sequence AS INTEGER);

SELECT project_id,actor_id,event,count(*) AS emitted
FROM platform_outbox
WHERE audit_resource LIKE 'project/parity-catalog-%'
GROUP BY project_id,actor_id,event
ORDER BY event;
