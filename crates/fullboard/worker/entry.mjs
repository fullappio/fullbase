import { WorkerEntrypoint } from "cloudflare:workers";
import RustWorker, { MqttBroker, Realtime } from "./build/worker/shim.mjs";

export { MqttBroker, Realtime };

export class AppwriteApi extends RustWorker {
  constructor(ctx, env) {
    const bindings = Object.create(env);
    Object.defineProperty(bindings, "APPWRITE_RUNTIME_GATEWAY", {
      value: (origin, project) => ctx.exports.RuntimeGateway({ props: { origin, project } }),
    });
    super(ctx, bindings);
  }
}

export default class Fullboard extends AppwriteApi {}

export class RuntimeGateway extends WorkerEntrypoint {
  async fetch(request) {
    const { origin, project } = this.ctx.props;
    const local = RustWorker.prototype.runtime_gateway_request(request, origin, project);
    return local ? this.ctx.exports.AppwriteApi.fetch(local) : new Response(null, { status: 403 });
  }
}
