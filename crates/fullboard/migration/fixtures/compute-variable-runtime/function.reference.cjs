module.exports = async ({ res }) => {
  const matches = process.env.TENANT_MARKER === 'synthetic-schedule-a'
    && process.env.TEST_SECRET === 'synthetic-private-a';
  return res.json({ matches }, 200);
};
