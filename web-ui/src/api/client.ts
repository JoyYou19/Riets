import * as toml from "toml";
import * as json2toml from "json2toml";
import type { DatabaseConfig } from "../types/database";
import type { DatabaseDictionary } from "../types/dictionary";

const BASE_URL: string = import.meta.env.VITE_API_URL ?? "";

export class ApiError extends Error {
  status: number;
  title: string;
  requestId?: string;
  responseBody?: unknown;

  constructor(status: number, title: string, message: string, requestId?: string, responseBody?: unknown) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.title = title;
    this.requestId = requestId;
    this.responseBody = responseBody;
  }
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null;

let authToken: string | null = null;
let onUnauthorized: (() => void) | null = null;

export const setAuthToken = (token: string | null) => {
  authToken = token;
};

export const setUnauthorizedHandler = (handler: (() => void) | null) => {
  onUnauthorized = handler;
};

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export interface RequestOptions {
  method?: Method;
  body?: unknown;
  TomlBody?: DatabaseConfig|DatabaseDictionary;
  signal?: AbortSignal;
  returnText?: boolean;
}

export const seg = (value: string) => encodeURIComponent(value);

export async function apiFetch<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const { method = "GET", body, signal } = options;

  const headers: Record<string, string> = { Accept: "application/json" };
  if (options.TomlBody !== undefined) headers["Content-Type"] = "text/plain";
  else if (body !== undefined) headers["Content-Type"] = "application/json";
  if (authToken) headers["X-Corelamo-Key"] = `${authToken}`;

  let res: Response;
  try {
    res = await fetch(`${BASE_URL}${path}`, {
      method,
      headers,
      body: options.TomlBody ? json2toml.default(options.TomlBody): (body === undefined ? undefined : JSON.stringify(body)),
      signal,
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") throw err;
    throw new ApiError(0, "Network error", "Could not reach the server.");
  }

  if (!res.ok) {
    let title = res.statusText || "Request failed";
    let message = title;
    let requestId: string | undefined;
    let responseBody: unknown;
    try {
      responseBody = await res.json();
      if (isRecord(responseBody)) {
        title = typeof responseBody.title === "string" ? responseBody.title : title;
        message = typeof responseBody.detail === "string" ? responseBody.detail : title;
        requestId = typeof responseBody.request_id === "string" ? responseBody.request_id : undefined;
      }
    } catch {
      /* body wasn't JSON */
    }

    if (res.status === 401 && authToken && onUnauthorized) onUnauthorized();
    throw new ApiError(res.status, title, message, requestId, responseBody);
  }

  if (res.status === 204) {
  return (options.returnText ? "" : undefined) as T;
  }

  const text = await res.text();

  if (!text) {
    return (options.returnText ? "" : undefined) as T;
  }

  if(options.returnText)return text as T;
  
  const isJson = res.headers.get("Content-Type")?.includes("application/json");
  return (isJson ? JSON.parse(text) : toml.parse(text)) as T;
}
