import type { ApiErrorBody } from "@gatekeeper/shared/api";

type ErrorDetail = ApiErrorBody["error"];

/** Every failed call. `status` is 0 without a complete answer. */
export class ApiError extends Error {
  readonly status: number;
  readonly detail: Partial<ErrorDetail>;

  constructor(status: number, message: string, detail: Partial<ErrorDetail> = {}) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.detail = detail;
  }
}

export const API = "/gatekeeper/api/";

/** `VITE_FIXTURES=1` on the dev server answers from fixtures; builds drop the branch and its module. */
async function send(path: string, init: RequestInit): Promise<Response> {
  if (import.meta.env.DEV && import.meta.env.VITE_FIXTURES === "1") {
    const { respond } = await import("./fixtures");
    return respond(path, init);
  }
  return fetch(API + path, init);
}

async function failure(response: Response): Promise<ApiError> {
  // While reconnecting, the tunnel client itself answers 503 with plain text.
  const body = (await response.json().catch(() => null)) as Partial<ApiErrorBody> | null;
  const detail = body?.error;
  return detail
    ? new ApiError(response.status, detail.message, detail)
    : new ApiError(response.status, `GateKeeper answered with status ${response.status}.`);
}

async function request<T>(method: string, path: string, init: RequestInit): Promise<T> {
  let response: Response;
  try {
    response = await send(path, { ...init, method });
    if (response.ok) return (response.status === 204 ? undefined : await response.json()) as T;
  } catch (error) {
    if (init.signal?.aborted) throw error;
    throw new ApiError(0, "GateKeeper cannot be reached. Is the tunnel connected?");
  }
  throw await failure(response);
}

function write<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers = new Headers({ "x-gatekeeper-csrf": "1" });
  if (body === undefined) return request(method, path, { headers });
  headers.set("content-type", "application/json");
  return request(method, path, { headers, body: JSON.stringify(body) });
}

/** The management API; paths are relative to `API`. */
export const api = {
  get: <T>(path: string, signal?: AbortSignal) => request<T>("GET", path, { signal }),
  post: <T>(path: string, body?: unknown) => write<T>("POST", path, body),
  put: <T>(path: string, body: unknown) => write<T>("PUT", path, body),
  delete: (path: string) => write<void>("DELETE", path),
};
