/** Stands in for the server when the dev server runs with `VITE_FIXTURES=1`. Edits last until reload. */
import * as service from "./service";
import * as tenant from "./tenant";

/** Whose role `me` has: a service admin's with `?role=service` and on the pages of the service. */
const isServiceAdmin = () =>
  new URLSearchParams(globalThis.location?.search).get("role") === "service" ||
  globalThis.location?.pathname.startsWith("/gatekeeper/service");

export function respond(url: string, init: RequestInit): Response {
  const [address = "", query] = url.split("?");
  // Every tenant answers with the same.
  const path = address.replace(/^service\/tenants\/[^/]+\/admin\//, "admin/");
  const { read, change } = path.startsWith("service/") ? service : tenant;
  const method = init.method ?? "GET";
  const body = init.body ? (JSON.parse(init.body as string) as tenant.Body) : {};
  const result =
    method === "GET"
      ? path === "me" && isServiceAdmin()
        ? service.me
        : read(path, new URLSearchParams(query))
      : change(method, path, body);
  return result === undefined ? new Response(null, { status: 204 }) : Response.json(result);
}
