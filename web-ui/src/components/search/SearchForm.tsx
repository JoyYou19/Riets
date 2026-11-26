import { useId } from "react";
import { FUZZINESS, type QueryNode } from "../../types/search";
import {
  childrenOf,
  COMBINATOR_KINDS,
  convert,
  fuzzinessOf,
  prefixLenOf,
  maxExpansionsOf,
  isCombinator,
  isMatchAllQuery,
  KIND_LABELS,
  kindOf,
  LEAF_KINDS,
  makeCombinator,
  MATCH_ALL,
  textOf,
  withFuzziness,
  withMaxExpansions,
  withPrefixLen,
  withText,
  type CombinatorKind,
  type NodeKind,
} from "../../utils/query";
import Button from "../ui/Button";

interface Props {
  query: QueryNode;
  onQueryChange: (q: QueryNode) => void;
  docs: number;
  onDocsChange: (n: number) => void;
  offset: number;
  onOffsetChange: (n: number) => void;
}

const inputClass =
  "rounded-md border border-gray-300 bg-white px-2 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500";

export default function SearchForm({ query, onQueryChange, docs, onDocsChange, offset, onOffsetChange }: Props) {
  return (
    <div className="flex flex-wrap items-start gap-4">
      <fieldset className="min-w-0 flex-1 basis-96">
        <legend className="mb-1 text-sm font-medium text-gray-700">Query</legend>
        <QueryBox query={query} onQueryChange={onQueryChange} depth={0} />
      </fieldset>
      <div>
        <label htmlFor="search-docs" className="mb-1 block text-sm font-medium text-gray-700">
          Results
        </label>
        <input
          id="search-docs"
          className={`${inputClass} w-20`}
          type="number"
          min={1}
          value={docs}
          onChange={(e) => {
            const n = e.target.valueAsNumber;
            if (Number.isInteger(n) && n >= 1) onDocsChange(n); // ignore "" and 0 mid-typing
          }}
        />
      </div>
      <div>
        <label htmlFor="search-offset" className="mb-1 block text-sm font-medium text-gray-700">
          Offset
        </label>
        <input
          id="search-offset"
          className={`${inputClass} w-20`}
          type="number"
          min={0}
          value={offset}
          onChange={(e) => {
            const n = e.target.valueAsNumber;
            if (Number.isInteger(n) && n >= 0) onOffsetChange(n);
          }}
        />
      </div>
    </div>
  );
}

interface QueryBoxProps {
  query: QueryNode;
  onQueryChange: (q: QueryNode) => void;
  onRemove?: () => void;
  depth: number;
}

/** One node of the query. Groups (AND/OR/WAND) render a QueryBox for each item, so it nests. */
function QueryBox({ query, onQueryChange, onRemove, depth }: QueryBoxProps) {
  const id = useId();
  const kind = kindOf(query);

  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        <label htmlFor={`${id}-kind`} className="sr-only">
          Match type
        </label>
        <select
          id={`${id}-kind`}
          value={kind ?? "all"}
          onChange={(e) => {
            const next = [...LEAF_KINDS, ...COMBINATOR_KINDS, ...MATCH_ALL].find((k) => k === e.target.value);
            if (next) onQueryChange(convert(query, next));
          }}
          className={`${inputClass} w-44`}
        >
          <optgroup label="Match">
            <option value="all">All</option>
            {LEAF_KINDS.map((k) => (
              <option key={k} value={k}>
                {KIND_LABELS[k]}
              </option>
            ))}
          </optgroup>
          <optgroup label="Group">
            {COMBINATOR_KINDS.map((k) => (
              <option key={k} value={k}>
                {KIND_LABELS[k]}
              </option>
            ))}
          </optgroup>
        </select>

        {query !== undefined && !isMatchAllQuery(query) && !isCombinator(query) && (
          <>
            <label htmlFor={`${id}-text`} className="sr-only">
              Search text
            </label>
            <input
              id={`${id}-text`}
              type="search"
              value={textOf(query)}
              onChange={(e) => onQueryChange(withText(query, e.target.value))}
              placeholder={kind ? PLACEHOLDERS[kind] : ""}
              autoFocus={depth === 0}
              className={`${inputClass} min-w-40 flex-1 font-mono`}
            />
          </>
        )}

        {kind === "fuzzy" && (
          <>
            <label htmlFor={`${id}-fuzz`} className="sr-only">
              Fuzziness
            </label>
            <select
              id={`${id}-fuzz`}
              value={fuzzinessOf(query) ?? ""}
              onChange={(e) => {
                const f =
                  e.target.value === ""
                    ? undefined
                    : FUZZINESS.find((value) => String(value) === e.target.value);
                onQueryChange(withFuzziness(query, f));
              }}
              className={`${inputClass} w-32`}
              title="Max edit distance"
            >
              <option value="">default</option>
              {FUZZINESS.map((f) => (
                <option key={f} value={f}>
                  {f === "auto" ? "auto" : `${f} edit${f === 1 ? "" : "s"}`}
                </option>
              ))}
            </select>
            <label htmlFor={`${id}-prefix`} className="sr-only">
              Prefix length
            </label>
            <input
              type="number"
              id={`${id}-prefix`}
              value={prefixLenOf(query) ?? 0}
              onChange={(e) => {
                const f =Number(e.target.value) == 0 ? undefined: Number(e.target.value);
                onQueryChange(withPrefixLen(query, f));
              }}
              className={`${inputClass} w-32`}
              title="prefix length"
            >
            </input>
            <label htmlFor={`${id}-expansions`} className="sr-only">
              Max expansions
            </label>
            <input
              type="number"
              id={`${id}-expansions`}
              value={maxExpansionsOf(query) ?? 50}
              onChange={(e) => {
                const f =Number(e.target.value) == 50 ? undefined: Number(e.target.value);
                onQueryChange(withMaxExpansions(query, f));
              }}
              className={`${inputClass} w-32`}
              title="prefix length"
            >
            </input>
          </>
        )}

        {onRemove && (
          <Button size="sm" variant="ghost" onClick={onRemove} aria-label="Remove this part" title="Remove">
            ✕
          </Button>
        )}
      </div>

      {isCombinator(query) && (
        <GroupItems query={query} kind={kind as CombinatorKind} onQueryChange={onQueryChange} depth={depth} />
      )}
    </div>
  );
}

function GroupItems({
  query,
  kind,
  onQueryChange,
  depth,
}: {
  query: Parameters<typeof childrenOf>[0];
  kind: CombinatorKind;
  onQueryChange: (q: QueryNode) => void;
  depth: number;
}) {
  const items = childrenOf(query);
  const setItems = (next: QueryNode[]) => onQueryChange(makeCombinator(kind, next));

  return (
    <div className="ml-3 space-y-2 border-l-2 border-gray-200 pl-3">
      {items.map((child, i) => (
        <QueryBox
          key={i}
          query={child}
          depth={depth + 1}
          onQueryChange={(updated) => setItems(items.map((c, j) => (j === i ? updated : c)))}
          onRemove={() => setItems(items.filter((_, j) => j !== i))}
        />
      ))}
      {items.length === 0 && <p className="text-xs text-gray-500">Empty group, add something to match.</p>}
      <Button size="sm" variant="ghost" className="text-blue-700" onClick={() => setItems([...items, ""])}>
        + Add
      </Button>
    </div>
  );
}

const PLACEHOLDERS: Record<NodeKind, string> = {
  all: "",
  text: "spiderman tom holand",
  exact: "Drama",
  fuzzy: "braev",
  phrase: "new york",
  AND: "",
  OR: "",
  WAND: "",
};