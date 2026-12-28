import type { Highlight, Sort } from "../types/search";

/** Reads a JSON value from a URL param. Missing or broken (hand-edited, cut off) → fallback. */
export function parseJson<T>(raw: string | null, fallback: T): T {
  if (raw === null) return fallback;
  try {
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

/** True for values not worth keeping in the URL or the request: undefined, null, "", [], {}. */
export function isEmptyJson(value: unknown): boolean {
  if (value === undefined || value === null || value === "") return true;
  if (Array.isArray(value)) return value.length === 0;
  if (typeof value === "object") return Object.keys(value).length === 0;
  return false;
}

/** Stores `value` as JSON under `key`, or removes the param when the value is empty. */
export function writeJson(next: URLSearchParams, key: string, value: unknown) {
  if (isEmptyJson(value)) next.delete(key);
  else next.set(key, JSON.stringify(value));
}

// ---- search-specific: what's actually worth sending ------------------------------

/** A sort with no fields does nothing, so it's left out. "blend" is the default mode, so it's dropped too. */
export function cleanSort(sort: Sort): Sort | undefined {
  const fields = sort.fields ?? {};
  if (Object.keys(fields).length === 0) return undefined;
  return sort.mode && sort.mode !== "blend" ? { mode: sort.mode, fields } : { fields };
}

/** A highlight with no fields highlights nothing, so it's left out. */
export function cleanHighlight(highlight: Highlight): Highlight | undefined {
  return Object.keys(highlight.fields ?? {}).length > 0 ? highlight : undefined;
}