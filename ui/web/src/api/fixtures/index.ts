/** Stands in for the server when the dev server runs with `VITE_FIXTURES=1`. Edits last until reload. */
import * as tenant from "./tenant";

export function respond(url: string, init: RequestInit): Response {
  const [path = "", query] = url.split("?");
  const method = init.method ?? "GET";
  const body = init.body ? (JSON.parse(init.body as string) as tenant.Body) : {};
  const result =
    method === "GET"
      ? tenant.read(path, new URLSearchParams(query))
      : tenant.change(method, path, body);
  return result === undefined ? new Response(null, { status: 204 }) : Response.json(result);
}
