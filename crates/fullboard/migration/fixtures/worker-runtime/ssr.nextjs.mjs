export default async function handle(request) {
  const url = new URL(request.url);
  const method = request.method;
  return Response.json({
    label: 'ssr', method, path: url.pathname, query: url.searchParams.get('note'),
    echo: method === 'POST' ? await request.text() : '',
    cookie: request.headers.get('cookie') ?? '',
    reserved: request.headers.get('x-appwrite-probe') ?? ''
  }, { status: method === 'POST' ? 201 : 200 });
}
