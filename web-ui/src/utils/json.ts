export type JsonObject = Record<string, unknown>;

export type ParseResult = { ok: true; value: JsonObject } | { ok: false; error: string };

/** Parses text that must be a JSON object ({ ... }), not an array or a bare value. */
export function parseJsonObject(text: string): ParseResult {
  if (!text.trim()) return { ok: false, error: "Enter a JSON object" };
  try {
    const value: unknown = JSON.parse(text);
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      return { ok: false, error: "Must be a JSON object: { ... }" };
    }
    return { ok: true, value: value as JsonObject };
  } catch (e) {
    return { ok: false, error: e instanceof Error ? e.message : "Invalid JSON" };
  }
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
const ID_FIELDS = ["id", "_id"];

export function getDocId(doc: JsonObject): string | undefined {
  for (const field of ID_FIELDS) {
    const v = doc[field];
    if (typeof v === "string" || typeof v === "number") return String(v);
  }
  return undefined;
}
