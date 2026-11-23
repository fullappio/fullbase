module.exports = async ({ res }) => res.json({
  resourceOverride: process.env.TENANT_MARKER === 'synthetic-schedule-a',
  inherited: process.env.PROJECT_RUNTIME_LABEL === 'fixture-a',
  rotated: process.env.PROJECT_RUNTIME_LABEL === 'fixture-a-rotated',
  privateValue: process.env.PROJECT_RUNTIME_SECRET === 'fixture-secret-a'
});
