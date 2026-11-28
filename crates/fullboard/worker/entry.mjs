import { WorkerEntrypoint } from "cloudflare:workers";
import RustWorker, { MqttBroker, Realtime } from "./build/worker/shim.mjs";
import { afterShared, forwardToStore, internalHost, projectStoreClass, storeTarget } from "./project_store.mjs";
import storeMigrations from "./store_migrations.mjs";

export { MqttBroker, Realtime };

// One SQLite Durable Object per `store` project (docs/per-project-storage.md).
export const ProjectStore = projectStoreClass(RustWorker, storeMigrations, Realtime);

export class AppwriteApi extends RustWorker {
  constructor(ctx, env) {
    const bindings = Object.create(env);
    Object.defineProperty(bindings, "APPWRITE_RUNTIME_GATEWAY", {
      value: (origin, project) => ctx.exports.RuntimeGateway({ props: { origin, project } }),
    });
    super(ctx, bindings);
  }

  async fetch(request) {
    // The store-routing header is set by the router only, never taken from a client.
    if (request.headers.has("x-fullboard-store-project")) {
      request = new Request(request, { headers: withoutStoreHeader(request.headers) });
    }
    if (internalHost(request)) return new Response("Not found", { status: 404 });
    const project = await storeTarget(request, this.env);
    if (project) return forwardToStore(this.env, project, request);
    return afterShared(this.env, request, await super.fetch(request));
  }
}

function withoutStoreHeader(headers) {
  const copy = new Headers(headers);
  copy.delete("x-fullboard-store-project");
  return copy;
}

export default class Fullboard extends AppwriteApi {}

export class RuntimeGateway extends WorkerEntrypoint {
  async fetch(request) {
    const { origin, project } = this.ctx.props;
    const local = RustWorker.prototype.runtime_gateway_request(request, origin, project);
    return local ? this.ctx.exports.AppwriteApi.fetch(local) : new Response(null, { status: 403 });
  }
}
