// Parses log text like:
// 2026-12-17 12:25:48.051+02:00 INFO WAL recovery started, records_to_replay: 0, shard_id: 0

export interface LogLine {
  index: number; // position in the original text, used as a stable key
  date: string; // "2026-12-17"
  clock: string; // "12:25:48.051"
  level: string; // "INFO", "WARN", ... ("" if the line couldn't be parsed)
  message: string; // "WAL recovery started"
  fields: [key: string, value: string][]; // [["records_to_replay","0"], ["shard_id","0"]]
  raw: string;
}

const LINE_RE = /^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}:\d{2}(?:\.\d+)?)(?:Z|[+-]\d{2}:?\d{2})?\s+([A-Z]+)\s+(.*)$/;
const FIELD_RE = /^([A-Za-z_][\w.]*): (.*)$/;

export function parseLogLine(raw: string, index: number): LogLine {
  const m = LINE_RE.exec(raw);
  if (!m) return { index, date: "", clock: "", level: "", message: raw, fields: [], raw };

  const [, date, clock, level, rest] = m;
  // "message, key: value, key: value": the first part is the message; later parts
  // that look like "key: value" are fields; anything else belongs to the message.
  const parts = rest.split(", ");
  let message = parts[0];
  const fields: [string, string][] = [];
  for (const part of parts.slice(1)) {
    const f = FIELD_RE.exec(part);
    if (f) fields.push([f[1], f[2]]);
    else if (fields.length === 0) message += ", " + part; // a comma inside the message itself
    else fields[fields.length - 1][1] += ", " + part; // a comma inside a field value
  }
  return { index, date, clock, level, message, fields, raw };
}

export function parseLogs(text: string): LogLine[] {
  return text
    .split("\n")
    .filter((l) => l.trim() !== "")
    .map(parseLogLine);
}

/** Display order for level filters; unknown levels go last. */
export const LEVEL_ORDER = ["ERROR", "WARN", "INFO", "DEBUG", "TRACE"];

export type LevelTone = "red" | "amber" | "blue" | "gray";
export const levelTone = (level: string): LevelTone =>
  level === "ERROR" ? "red" : level === "WARN" ? "amber" : level === "INFO" ? "blue" : "gray";