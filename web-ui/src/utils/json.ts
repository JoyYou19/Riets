export type JsonObject = Record<string, unknown>;

export type ParseResult<T> = { ok: true; value: T } | { ok: false; error: string };

const isPlainObject = (v: unknown): v is JsonObject =>
  typeof v === "object" && v !== null && !Array.isArray(v);

/** JSON.parse that returns a result instead of throwing. */
function parse(text: string): ParseResult<unknown> {
  if (!text.trim()) return { ok: false, error: "Enter some JSON" };
  try {
    return { ok: true, value: JSON.parse(text) };
  } catch (e) {
    return { ok: false, error: e instanceof Error ? e.message : "Invalid JSON" };
  }
}

/** Exactly one object: { ... } */
export function parseJsonObject(text: string): ParseResult<JsonObject> {
  const r = parse(text);
  if (!r.ok) return r;
  if (!isPlainObject(r.value)) return { ok: false, error: "Must be a JSON object: { ... }" };
  return { ok: true, value: r.value };
}

/**
 * One object or an array of objects: { ... } or [{ ... }, { ... }].
 * Always returns an array, so callers handle a single case.
 */
export function parseJsonObjects(text: string): ParseResult<JsonObject[]> {
  const r = parse(text);
  if (!r.ok) return r;

  if (isPlainObject(r.value)) return { ok: true, value: [r.value] };

  if (Array.isArray(r.value)) {
    if (r.value.length === 0) return { ok: false, error: "Array is empty" };
    const bad = r.value.findIndex((item) => !isPlainObject(item));
    if (bad !== -1) return { ok: false, error: `Item ${bad} is not an object` };
    return { ok: true, value: r.value as JsonObject[] };
  }

  return { ok: false, error: "Must be an object { ... } or an array [{ ... }]" };
}

export const pretty = (value: unknown) => JSON.stringify(value, null, 2);

/** "a, b  c\nd" → ["a", "b", "c", "d"] (duplicates removed) */
export const parseIds = (text: string) => [
  ...new Set(
    text
      .split(/[\s,]+/)
      .map((s) => s.trim())
      .filter(Boolean),
  ),
];

// NOTE: change to the field your documents use as their id.
// kad policy bus tad dabut no vina id field
const ID_FIELDS = ["id", "_id"];

export function getDocId(doc: JsonObject): string | undefined {
  for (const field of ID_FIELDS) {
    const v = doc[field];
    if (typeof v === "string" || typeof v === "number") return String(v);
  }
  return undefined;
}