import { Buffer } from "node:buffer";

const response = {
  empty: () => new Response(null, { status: 204 }),
  json: (body, status = 200, headers = {}) => Response.json(body, { status, headers }),
  binary: (body, status = 200, headers = {}) => new Response(body, { status, headers }),
  text: (body, status = 200, headers = {}) => new Response(String(body), { status, headers }),
  redirect: (location, status = 301, headers = {}) => {
    const forwarded = new Headers(headers);
    forwarded.set("Location", location);
    return new Response(null, { status, headers: forwarded });
  },
};

response.send = response.text;

export default {
  async fetch(request, env, context) {
    if (typeof program?.fetch === "function") {
      return program.fetch(request, env, context);
    }
    const run = typeof program === "function" ? program : program?.default;
    if (typeof run !== "function") {
      return new Response("Deployment does not export a function.", { status: 500 });
    }
    const url = new URL(request.url);
    const headers = Object.fromEntries(request.headers.entries());
    const bodyBinary = Buffer.from(await request.arrayBuffer());
    const bodyText = bodyBinary.toString("utf8");
    const req = {
      headers,
      method: request.method,
      scheme: url.protocol.slice(0, -1),
      host: url.hostname,
      port: url.port || (url.protocol === "https:" ? "443" : "80"),
      path: url.pathname,
      queryString: url.search.slice(1),
      query: Object.fromEntries(url.searchParams),
      url: url.href,
      bodyBinary,
      bodyText,
      get bodyJson() { return JSON.parse(bodyText); },
      get body() { return headers["content-type"]?.includes("application/json") ? this.bodyJson : bodyText; },
    };
    const result = await run({ req, res: response, log: console.log, error: console.error });
    return result instanceof Response ? result : response.empty();
  },
};
