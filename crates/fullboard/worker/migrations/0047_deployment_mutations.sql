ALTER TABLE platform_compute_deployments ADD COLUMN build_started_at_ms INTEGER;
ALTER TABLE platform_compute_deployments ADD COLUMN build_ended_at_ms INTEGER;

CREATE TRIGGER platform_compute_deployment_detach AFTER DELETE ON platform_compute_deployments
BEGIN
    DELETE FROM platform_proxy_rules
    WHERE project_id=OLD.project_id
      AND json_extract(document,'$.trigger')='deployment'
      AND json_extract(document,'$.type')='deployment'
      AND json_extract(document,'$.deploymentResourceType')=OLD.resource_kind
      AND json_extract(document,'$.deploymentResourceId')=OLD.resource_id
      AND CAST(json_extract(metadata,'$.deploymentResourceInternalId') AS TEXT)=OLD.resource_sequence
      AND json_extract(document,'$.deploymentId')=OLD.id
      AND CAST(json_extract(metadata,'$.deploymentInternalId') AS TEXT)=OLD.source_sequence;

    UPDATE platform_compute_resources
    SET document=json_set(json_patch(document, coalesce((
          SELECT json_object('latestDeploymentId',d.id,
                     'latestDeploymentCreatedAt',coalesce(json_extract(d.document,'$."$createdAt"'),
                         strftime('%Y-%m-%dT%H:%M:%f+00:00',d.created_at_ms/1000.0,'unixepoch')),
                     'latestDeploymentStatus',d.status)
          FROM platform_compute_deployments d
          WHERE (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)=
            (OLD.project_id,OLD.resource_kind,OLD.resource_id,OLD.resource_sequence)
          AND coalesce(json_extract(d.document,'$.resourceType'),d.resource_kind||'s')=d.resource_kind||'s'
          ORDER BY d.created_at_ms DESC, length(d.source_sequence) DESC,d.source_sequence DESC
          LIMIT 1
      ),'{"latestDeploymentId":"","latestDeploymentCreatedAt":"","latestDeploymentStatus":""}')),
      '$."$updatedAt"',strftime('%Y-%m-%dT%H:%M:%f+00:00','now'))
    WHERE (project_id,kind,id,source_sequence)=(OLD.project_id,OLD.resource_kind,OLD.resource_id,OLD.resource_sequence)
      AND json_extract(document,'$.latestDeploymentId')=OLD.id;

    UPDATE platform_compute_resources
    SET active_deployment_id='',
        document=CASE WHEN document='{}' THEN document
             ELSE json_patch(json_set(document,'$.deploymentId','','$.deploymentCreatedAt','',
                      '$."$updatedAt"',strftime('%Y-%m-%dT%H:%M:%f+00:00','now')),
                      CASE WHEN kind='site' THEN '{"deploymentScreenshotLight":"","deploymentScreenshotDark":""}'
                           ELSE '{}' END) END
    WHERE (project_id,kind,id,source_sequence)=(OLD.project_id,OLD.resource_kind,OLD.resource_id,OLD.resource_sequence)
      AND active_deployment_id=OLD.id;
END;
