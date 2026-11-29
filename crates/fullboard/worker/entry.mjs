import { DurableObject, WorkerEntrypoint } from "cloudflare:workers";
import RustWorker, { MqttBroker, Realtime } from "./build/worker/shim.mjs";
import {
  afterShared,
  internalHost,
  migrateStores,
  migratingResponse,
  projectRealtimeClass,
  projectStoreClass,
  runInWorker,
  storeBookmarksClass,
  storeTarget,
} from "./project_store.mjs";
import storeMigrations from "./store_migrations.mjs";

export { MqttBroker, Realtime };

// One SQLite Durable Object per `store` project (docs/per-project-storage.md).
export const ProjectStore = projectStoreClass(RustWorker, storeMigrations, Realtime, DurableObject);
// Each store project's realtime sockets, off the store's single writer.
export const ProjectRealtime = projectRealtimeClass(Realtime, DurableObject);
// Session consistency: each client's last write position, per project.
export const StoreBookmarks = storeBookmarksClass(DurableObject);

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
    const target = await storeTarget(request, this.env);
    if (target?.state === "migrating") return migratingResponse();
    if (target) return runInWorker(RustWorker, this.env, this.ctx, target.project, request);
    return afterShared(this.env, request, await super.fetch(request));
  }

  async scheduled(event) {
    await super.scheduled(event);
    // Queued moves of existing projects into their stores, one bounded step a minute.
    await migrateStores(this.env).catch((error) => console.error(`Store migrations: ${error}`));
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
    // A guest reaches the Internet like an Appwrite function; only its own API host is
    // routed locally, through the project-scoped checks below.
    const route = RustWorker.prototype.runtime_gateway_route(request.url, origin);
    if (route === "internet") return fetch(request);
    if (route !== "api") return new Response(null, { status: 403 });
    const local = RustWorker.prototype.runtime_gateway_request(request, origin, project);
    return local ? this.ctx.exports.AppwriteApi.fetch(local) : new Response(null, { status: 403 });
  }
}
