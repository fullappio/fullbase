function report(env) {
  const kind = env.APPWRITE_SITE_ID ? 'SITE' : 'FUNCTION';
  const fields = {};
  for (const suffix of ['ID', 'NAME', 'PROJECT_ID', 'DEPLOYMENT', 'RUNTIME_NAME', 'RUNTIME_VERSION', 'CPUS', 'MEMORY', 'API_ENDPOINT']) {
    fields[suffix] = env['APPWRITE_' + kind + '_' + suffix] ?? null;
  }
  return {
    kind,
    fields,
    region: env.APPWRITE_REGION ?? null,
    version: env.APPWRITE_VERSION ?? null,
    deploymentType: env.APPWRITE_DEPLOYMENT_TYPE ?? null,
    repository: env.APPWRITE_VCS_REPOSITORY_ID ?? null,
    branch: env.APPWRITE_VCS_REPOSITORY_BRANCH ?? null,
    commit: env.APPWRITE_VCS_COMMIT_HASH ?? null,
    rootDirectory: env.APPWRITE_VCS_ROOT_DIRECTORY ?? null
  };
}

export default async function handle(request, env) {
  return Response.json(report(env));
}
