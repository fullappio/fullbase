module.exports = async ({ req, res }) => {
  const project = process.env.APPWRITE_FUNCTION_PROJECT_ID;
  const endpoint = process.env.APPWRITE_FUNCTION_API_ENDPOINT;
  const headers = { 'x-appwrite-project': project, 'x-appwrite-key': req.headers['x-appwrite-key'] };
  const read = await fetch(`${endpoint}/users`, { headers });
  const write = await fetch(`${endpoint}/users`, {
    method: 'POST',
    headers: { ...headers, 'content-type': 'application/json' },
    body: JSON.stringify({ userId: 'unexpected-runtime-write', email: 'unexpected@example.test' }),
  });
  const body = await read.json();
  return res.json({ project, read: read.status, write: write.status, total: body.total });
};
