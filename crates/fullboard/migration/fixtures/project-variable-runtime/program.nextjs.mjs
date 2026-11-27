export default async function handle(request, env) {
  return Response.json({
    resourceOverride: env.TENANT_MARKER === 'synthetic-schedule-a',
    inherited: env.PROJECT_RUNTIME_LABEL === 'fixture-a',
    rotated: env.PROJECT_RUNTIME_LABEL === 'fixture-a-rotated',
    privateValue: env.PROJECT_RUNTIME_SECRET === 'fixture-secret-a'
  });
}
