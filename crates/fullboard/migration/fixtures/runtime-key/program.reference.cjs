module.exports = async ({ req, res }) => {
  const token = req.headers['x-appwrite-key'] ?? '';
  const payload = token.split('.')[1];
  const claims = payload ? JSON.parse(Buffer.from(payload, 'base64url').toString('utf8')) : {};
  return res.json({
    token,
    scopes: claims.scopes ?? [],
    project: claims.projectId ?? '',
    lifetime: claims.exp - claims.iat
  });
};
