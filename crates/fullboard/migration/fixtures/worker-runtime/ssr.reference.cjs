module.exports = async ({ req, res }) => {
  const method = req.method;
  return res.json({
    label: 'ssr', method, path: req.path, query: req.query.note ?? null,
    echo: method === 'POST' ? req.bodyText : '',
    cookie: req.headers.cookie ?? '',
    reserved: req.headers['x-appwrite-probe'] ?? ''
  }, method === 'POST' ? 201 : 200);
};
