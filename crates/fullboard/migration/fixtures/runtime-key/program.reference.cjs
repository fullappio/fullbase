module.exports = async ({ req, res }) => {
  const token = req.headers['x-appwrite-key'] ?? '';
  const payload = token.split('.')[1];
  const claims = payload ? JSON.parse(Buffer.from(payload, 'base64url').toString('utf8')) : {};
  const now = Math.floor(Date.now() / 1000);
  return res.json({
    token,
    scopes: claims.scopes ?? [],
    project: claims.projectId ?? '',
    // The key must expire within the function timeout plus the router's 60 s
    // grace (general.php:436); the reference key carries no `iat`, so the
    // window is measured from now.
    expiresWithinTimeout: claims.exp > now && claims.exp - now <= 61
  });
};
