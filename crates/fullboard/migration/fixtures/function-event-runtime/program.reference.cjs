function matches(headers, payload) {
  if (headers['x-appwrite-trigger'] !== 'event' || typeof payload !== 'object' || payload === null) {
    return false;
  }
  const source = headers['x-appwrite-event'];
  if (source === 'users.event.subject.create') {
    return payload.$id === 'event.subject' && payload.name === 'Synthetic event subject'
      && !payload.password && !payload.secret;
  }
  return source === 'tablesdb.event-db.tables.event-items.rows.event-row.create'
    && payload.$id === 'event-row' && payload.tag === 'event-payload';
}

module.exports = async ({ req, res }) => {
  const ok = matches(req.headers, req.bodyJson);
  return res.json({ ok }, ok ? 200 : 422);
};
