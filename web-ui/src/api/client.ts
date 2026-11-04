// The single place that talks HTTP. Every api/*.ts function goes through apiFetch.

const BASE_URL: string = import.meta.env.VITE_API_URL ?? "";

/** Thrown for any non-2xx response (or a network failure, with status 0). */
export class ApiError extends Error {
  status: number;
  title: string;
  requestId?: string;

  constructor(status: number, title: string, message: string, requestId?: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.title = title;
    this.requestId = requestId;
  }
}

// ---- auth token -------------------------------------------------------------

let authToken: string | null = null;
let onUnauthorized: (() => void) | null = null;

/** Called by AuthContext on login/logout. */
export const setAuthToken = (token: string | null) => {
  authToken = token;
};

/** Called once by AuthContext so a 401 anywhere logs the user out. */
export const setUnauthorizedHandler = (handler: (() => void) | null) => {
  onUnauthorized = handler;
};

// ---- fetch wrapper ------------------------------------------------------------

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export interface RequestOptions {
  method?: Method;
  body?: unknown; // serialized to JSON for you
  signal?: AbortSignal; // React Query passes this so stale requests get cancelled
}

/** Encode a value for use as one path segment (db names, usernames). */
export const seg = (value: string) => encodeURIComponent(value);

export async function apiFetch<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const { method = "GET", body, signal } = options;

  const headers: Record<string, string> = { Accept: "application/json" };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  if (authToken) headers["X-Corelamo-Key"] = `${authToken}`;

  let res: Response;
  try {
    res = await fetch(`${BASE_URL}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      signal,
    });
  } catch (err) {
    // Let React Query see cancellations as cancellations, not as errors.
    if (err instanceof DOMException && err.name === "AbortError") throw err;
    throw new ApiError(0, "Network error", "Could not reach the server.");
  }

  if (!res.ok) {
    // Server errors follow the same envelope: { status, title, instance, request_id, ... }
    let title = res.statusText || "Request failed";
    let message = title;
    let requestId: string | undefined;
    try {
      const err = (await res.json()) as { title?: string; detail?: string; request_id?: string };
      title = err.title ?? title;
      message = err.detail ?? title;
      requestId = err.request_id;
    } catch {
      /* body wasn't JSON */
    }

    if (res.status === 401 && authToken && onUnauthorized) onUnauthorized();
    throw new ApiError(res.status, title, message, requestId);
  }

  if (res.status === 204) return undefined as T;
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}
