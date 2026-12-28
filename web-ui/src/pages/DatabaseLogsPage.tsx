import { useDeferredValue, useMemo, useState, type ReactNode } from "react";
import { useParams } from "react-router";
import Button from "../components/ui/Button";
import ConfirmDialog from "../components/ui/ConfirmDialog";
import EmptyState from "../components/ui/EmptyState";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import Spinner from "../components/ui/Spinner";
import { useClearLogs, useLogs } from "../hooks/useLogs";
import { LEVEL_ORDER, levelTone, parseLogs, type LevelTone, type LogLine } from "../utils/logs";

const PAGE = 500; // rows rendered at once; long logs get a "show more" button

const levelClass: Record<LevelTone, string> = {
  red: "text-danger-fg",
  amber: "text-warning-fg",
  blue: "text-accent-fg",
  gray: "text-fg-soft",
};

const rowTint: Record<LevelTone, string> = {
  red: "bg-danger-soft/60",
  amber: "bg-warning-soft/60",
  blue: "",
  gray: "",
};

type FieldFilter = { key: string; value: string } | null;

export default function DatabaseLogsPage() {
  const { name = "" } = useParams();
  const [live, setLive] = useState(false);
  const { logs, isLoading, isRefreshing, error, refetch } = useLogs(name, undefined, { live });
  const clear = useClearLogs(name);
  const [confirmClear, setConfirmClear] = useState(false);

  const [search, setSearch] = useState("");
  const query = useDeferredValue(search.trim().toLowerCase()); // keeps typing smooth on big logs
  const [hiddenLevels, setHiddenLevels] = useState<Set<string>>(new Set());
  const [field, setField] = useState<FieldFilter>(null);
  const [newestFirst, setNewestFirst] = useState(true);
  const [limit, setLimit] = useState(PAGE);

  const lines = useMemo(() => parseLogs(logs), [logs]);

  const levelCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const l of lines) if (l.level) counts.set(l.level, (counts.get(l.level) ?? 0) + 1);
    return [...counts].sort(
      ([a], [b]) => (LEVEL_ORDER.indexOf(a) + 1 || 99) - (LEVEL_ORDER.indexOf(b) + 1 || 99),
    );
  }, [lines]);

  const filtered = useMemo(() => {
    const out = lines.filter(
      (l) =>
        !hiddenLevels.has(l.level) &&
        (!field || l.fields.some(([k, v]) => k === field.key && v === field.value)) &&
        (!query || l.raw.toLowerCase().includes(query)),
    );
    return newestFirst ? out.reverse() : out;
  }, [lines, hiddenLevels, field, query, newestFirst]);

  const shown = filtered.slice(0, limit);
  const filtering = hiddenLevels.size > 0 || field !== null || query !== "";

  const toggleLevel = (level: string) =>
    setHiddenLevels((prev) => {
      const next = new Set(prev);
      if (next.has(level)){next.delete(level)}else{next.add(level)};
      return next;
    });

  return (
    <div className="space-y-4">
      {/* toolbar */}
      <div className="flex flex-wrap items-center gap-2">
        <input
          type="search"
          aria-label="Search logs"
          placeholder="Search logs"
          value={search}
          onChange={(e) => {
            setSearch(e.target.value);
            setLimit(PAGE);
          }}
          className="min-w-48 flex-1 rounded-md border border-line-strong bg-surface px-3 py-1.5 text-sm outline-none focus:ring-2 focus:ring-accent"
        />
        <div className="flex flex-wrap gap-1" role="group" aria-label="Levels">
          {levelCounts.map(([level, count]) => {
            const on = !hiddenLevels.has(level);
            return (
              <button
                key={level}
                type="button"
                aria-pressed={on}
                onClick={() => toggleLevel(level)}
                className={`cursor-pointer rounded-full px-2.5 py-0.5 font-semibold text-xs ${
                  on ? levelClass[levelTone(level)] : "bg-surface text-faint ring-line-soft line-through"
                }`}
                title={on ? `Hide ${level}` : `Show ${level}`}
              >
                {level} {count}
              </button>
            );
          })}
        </div>
        <label className="flex items-center gap-1.5 text-sm text-fg-soft">
          <input type="checkbox" className="size-4 accent-accent" checked={live} onChange={(e) => setLive(e.target.checked)} />
          Live
        </label>
        <Button size="sm" onClick={() => setNewestFirst((v) => !v)} title="Change order">
          {newestFirst ? "Newest first" : "Oldest first"}
        </Button>
        <Button size="sm" onClick={() => refetch()} loading={isRefreshing && !isLoading}>
          Refresh
        </Button>
        <Button
          size="sm"
          variant="ghost"
          className="text-danger-fg"
          disabled={lines.length === 0}
          onClick={() => {
            clear.reset();
            setConfirmClear(true);
          }}
        >
          Clear logs
        </Button>
      </div>

      {field && (
        <div className="flex items-center gap-2 text-sm text-fg-soft">
          Only lines with
          <span className="rounded bg-accent-soft px-2 py-0.5 font-mono text-xs text-accent-fg">
            {field.key}: {field.value}
          </span>
          <Button size="sm" variant="ghost" onClick={() => setField(null)}>
            Remove
          </Button>
        </div>
      )}

      {/* body */}
      {isLoading ? (
        <Loading label="Loading logs…" />
      ) : error ? (
        <ErrorMessage error={error} prefix="Couldn't load logs" />
      ) : lines.length === 0 ? (
        <EmptyState title="No log lines">Logs appear here as the database starts, indexes and backs up.</EmptyState>
      ) : (
        <>
          <p className="flex items-center gap-2 text-xs text-muted">
            {filtering ? `${filtered.length} of ${lines.length} lines` : `${lines.length} lines`}
            {live && isRefreshing && <Spinner size="sm" />}
          </p>
          {filtered.length === 0 ? (
            <EmptyState title="Nothing matches">Change the search or level filters.</EmptyState>
          ) : (
            <div className="overflow-x-auto rounded-lg border border-line bg-surface">
              <table className="w-full font-mono text-xs">
                <tbody>
                  {shown.map((line, i) => (
                    <LogRow
                      key={line.index}
                      line={line}
                      showDate={i === 0 || shown[i - 1].date !== line.date}
                      query={query}
                      onFieldClick={(key, value) => {
                        setField({ key, value });
                        setLimit(PAGE);
                      }}
                    />
                  ))}
                </tbody>
              </table>
              {filtered.length > limit && (
                <div className="border-t border-line-soft p-2 text-center">
                  <Button size="sm" variant="ghost" onClick={() => setLimit((n) => n + PAGE)}>
                    Show {Math.min(PAGE, filtered.length - limit)} more ({filtered.length - limit} hidden)
                  </Button>
                </div>
              )}
            </div>
          )}
        </>
      )}

      {confirmClear && (
        <ConfirmDialog
          title="Clear logs"
          message={
            <>
              Delete all logs for <span className="font-mono">{name}</span>? This can't be undone.
            </>
          }
          confirmLabel="Clear logs"
          loading={clear.isPending}
          error={clear.error}
          onClose={() => setConfirmClear(false)}
          onConfirm={() => clear.mutate(undefined, { onSuccess: () => setConfirmClear(false) })}
        />
      )}
    </div>
  );
}

function LogRow({
  line,
  showDate,
  query,
  onFieldClick,
}: {
  line: LogLine;
  showDate: boolean;
  query: string;
  onFieldClick: (key: string, value: string) => void;
}) {
  const tone = levelTone(line.level);
  return (
    <>
      {showDate && line.date && (
        <tr>
          <td colSpan={3} className="border-b border-line-soft bg-subtle px-3 py-1 text-[11px] font-semibold text-muted">
            {line.date}
          </td>
        </tr>
      )}
      <tr className={`border-b border-line-soft align-top ${rowTint[tone]}`}>
        <td className="whitespace-nowrap px-3 py-1 text-faint tabular-nums">{line.clock}</td>
        <td className="px-1 py-1">
          {line.level && (
            <span className={`inline-block w-12 text-center text-[10px] font-semibold ${levelClass[tone]}`}>
              {line.level}
            </span>
          )}
        </td>
        <td className="w-full px-3 py-1 text-fg">
          <span className="whitespace-pre-wrap wrap-break-word">
            <Highlight text={line.message} query={query} />
          </span>
          {line.fields.map(([key, value]) => (
            <button
              key={key}
              type="button"
              onClick={() => onFieldClick(key, value)}
              title={`Show only lines with ${key}: ${value}`}
              className="ml-2 cursor-pointer rounded bg-subtle px-1.5 text-fg-soft hover:bg-accent-soft"
            >
              <span className="text-faint">{key}</span> <Highlight text={value} query={query} />
            </button>
          ))}
        </td>
      </tr>
    </>
  );
}

/** Marks the search term inside text (plain React elements, no HTML injection). */
function Highlight({ text, query }: { text: string; query: string }) {
  if (!query) return <>{text}</>;
  const lower = text.toLowerCase();
  const out: ReactNode[] = [];
  let from = 0;
  for (let at = lower.indexOf(query); at !== -1; at = lower.indexOf(query, from)) {
    out.push(text.slice(from, at), <mark key={at} className="rounded-sm bg-highlight text-highlight-fg">{text.slice(at, at + query.length)}</mark>);
    from = at + query.length;
  }
  out.push(text.slice(from));
  return <>{out}</>;
}