import { useId, useMemo, useState } from "react";
import { FUZZINESS, type Filters, type QueryNode, type Sort, type Highlight } from "../../types/search";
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
import { useDebounce } from "../../hooks/useDebounce";
import { useDidYouMean } from "../../hooks/useSearch";
import SearchOptions from "./SearchOptions";
import type { FieldType } from "../../types/database";

interface Props {
  onReset: () => void;
  onSubmit: () => void;
  all_fields: Record<string, FieldType>,
  db_name: string,
  query: QueryNode;
  onQueryChange: (q: QueryNode) => void;
  filters: Filters;
  onFiltersChange: (f: Filters) => void;
  searchFields: string[];
  onSearchFieldsChange: (f: string[]) => void;
  docs: number;
  onDocsChange: (n: number) => void;
  offset: number;
  onOffsetChange: (n: number) => void;
  returnFields: Record<string, boolean>;
  onReturnFieldsChange: (r: Record<string, boolean>) => void;
  sort: Sort;
  onSortChange: (s: Sort) => void;
  highlight: Highlight;
  onHighlightChange: (h: Highlight) => void;
  wildcardEnabled: boolean,
  onWildcardEnabledChange: (n: boolean) => void;
}

const inputClass =
  "rounded-md border border-gray-300 bg-white px-2 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500";

export default function SearchForm({ onReset, onSubmit, all_fields, db_name, query, onQueryChange, filters, onFiltersChange, searchFields, onSearchFieldsChange, docs, onDocsChange, offset, returnFields, onReturnFieldsChange, sort, onSortChange, highlight, onHighlightChange, onOffsetChange, wildcardEnabled, onWildcardEnabledChange }: Props) {
  const [showOptions, setShowOptions]=useState(false);
  const [boxQuery, setBoxQuery] =useState<QueryNode>(query);
  return (
    <div className="flex flex-col gap-2">
      <form
        className="flex flex-wrap items-start gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          onQueryChange(boxQuery);
          onSubmit?.();
        }}
      >
        <fieldset className="min-w-0 flex-1 basis-96">
          <div className="flex justify-between">
            <label className="text-sm font-medium text-gray-700">Query</label>
            <Button id="reset-query" size="sm" variant="ghost" onClick={()=>setBoxQuery("")}>
              Reset
            </Button>
          </div>
          <QueryBox db_name={db_name} query={boxQuery} onQueryChange={setBoxQuery} depth={0} />
        </fieldset>
        <Button id="search-btn" type="submit" className="mt-6">
          ⌕
        </Button>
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
      </form>
      <div className="flex flex-col">
        {showOptions ? (
            <>
              <div className="flex justify-between">
                <span className="cursor-pointer mb-1 text-sm font-medium text-gray-700" onClick={()=>setShowOptions(false)}>
                  Search options &#11206;
                  </span>
                <Button size="sm" variant="ghost" title="reset options" onClick={onReset}>
                  Reset
                </Button>
              </div>
              <SearchOptions
                allFields={all_fields}
                filters={filters} onFiltersChange={onFiltersChange}
                searchFields={searchFields} onSearchFieldsChange={onSearchFieldsChange}
                returnFields={returnFields} onReturnFieldsChange={onReturnFieldsChange}
                sort={sort} onSortChange={onSortChange}
                highlight={highlight} onHighlightChange={onHighlightChange}
                wildcardEnabled={wildcardEnabled} onWildcardEnabledChange={onWildcardEnabledChange}
              />
            </>
          ):(
            <div className="flex justify-between">
              <span className="cursor-pointer mb-1 text-sm font-medium text-gray-700" onClick={()=>setShowOptions(true)}>
                Search options &#11208;
              </span>
              <Button size="sm" variant="ghost" title="reset options" onClick={onReset}>
                Reset
              </Button>
            </div>
          )
        }
      </div>
    </div>
  );
}

interface QueryBoxProps {
  db_name: string,
  query: QueryNode;
  onQueryChange: (q: QueryNode) => void;
  onRemove?: () => void;
  depth: number;
}

function QueryBox({ db_name, query, onQueryChange, onRemove, depth }: QueryBoxProps) {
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
            <AutocompleteInput
              id={`${id}-text`}
              db_name={db_name}
              value={textOf(query)}
              onChange={(v) => onQueryChange(withText(query, v))}
              placeholder={kind ? PLACEHOLDERS[kind] : ""}
              autoFocus={depth === 0}
            />
          </>
        )
        }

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
        <GroupItems db_name={db_name} query={query} kind={kind as CombinatorKind} onQueryChange={onQueryChange} depth={depth} />
      )}
    </div>
  );
}

function buildOptions(
  input: string,
  corrected: string | undefined,
  words: { word: string; suggestions: string[] }[] | undefined,
): string[] {
  const out: string[] = [];
  const seen = new Set<string>([input.trim()]);
  const push = (s: string) => {
    const t = s.trim();
    if (t && !seen.has(t)) {
      seen.add(t);
      out.push(t);
    }
  };
  if (corrected) push(corrected);
  if (words?.length) {
    const base = corrected ? corrected.trim().split(/\s+/) : words.map((w) => w.word);
    // Only swap words when the corrected string lines up word-for-word with the suggestions.
    const aligned = base.length === words.length ? base : words.map((w) => w.word);
    words.forEach((w, i) => {
      for (const alt of w.suggestions) {
        push(aligned.map((orig, j) => (j === i ? alt : orig)).join(" "));
      }
    });
  }
  return out;
}

function AutocompleteInput({
  id,
  db_name,
  value,
  onChange,
  placeholder,
  autoFocus,
}: {
  id: string;
  db_name: string;
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  autoFocus?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const debounced = useDebounce(value, 300);
  const { data } = useDidYouMean(db_name, { value: debounced });

  // Ignore results for text the user has since changed.
  const fresh = data !== undefined && debounced === value && value.trim() !== "";
  const options = useMemo(
    () => (fresh ? buildOptions(value, data.corrected, data.suggestions) : []),
    [fresh, value, data],
  );
  const show = open && options.length > 0;
  const listId = `${id}-list`;

  const choose = (opt: string) => {
    onChange(opt);
    setOpen(false);
    setActive(-1);
  };

  return (
    <div className="relative min-w-40 flex-1">
      <input
        id={id}
        type="search"
        role="combobox"
        aria-autocomplete="list"
        aria-expanded={show}
        aria-controls={listId}
        aria-activedescendant={show && active >= 0 ? `${listId}-${active}` : undefined}
        autoComplete="off"
        value={value}
        onChange={(e) => {
          onChange(e.target.value);
          setOpen(true);
          setActive(-1);
        }}
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        onKeyDown={(e) => {
          if (!show) {
            if (e.key === "ArrowDown" && options.length) {
              e.preventDefault();
              setOpen(true);
              setActive(0);
            }
            return;
          }
          if (e.key === "ArrowDown") {
            e.preventDefault();
            setActive((a) => (a + 1) % options.length);
          } else if (e.key === "ArrowUp") {
            e.preventDefault();
            setActive((a) => (a <= 0 ? options.length - 1 : a - 1));
          } else if ((e.key === "Enter" || e.key === "Tab") && active >= 0) {
            e.preventDefault(); // pick the suggestion instead of submitting the form
            choose(options[active]);
          } else if (e.key === "Escape") {
            e.preventDefault();
            setOpen(false);
            setActive(-1);
          }
        }}
        placeholder={placeholder}
        autoFocus={autoFocus}
        className={`${inputClass} w-full font-mono`}
      />
      {show && (
        <ul
          id={listId}
          role="listbox"
          className="absolute left-0 right-0 z-10 mt-1 max-h-60 overflow-auto rounded-md border border-gray-300 bg-white py-1 text-sm shadow-lg"
        >
          {options.map((opt, i) => (
            <li
              key={opt}
              id={`${listId}-${i}`}
              role="option"
              aria-selected={i === active}
              // mousedown + preventDefault keeps focus in the input so onBlur doesn't close first
              onMouseDown={(e) => {
                e.preventDefault();
                choose(opt);
              }}
              onMouseEnter={() => setActive(i)}
              className={`cursor-pointer px-2 py-1 font-mono ${i === active ? "bg-blue-100" : ""}`}
            >
              {opt}
              {i === 0 && opt === data?.corrected.trim() && (
                <span className="ml-2 text-xs text-gray-500">best match</span>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function GroupItems({
  db_name,
  query,
  kind,
  onQueryChange,
  depth,
}: {
  db_name: string,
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
          db_name={db_name}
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
  text: "spiderman tom holland",
  exact: "Drama",
  fuzzy: "braev",
  phrase: "new york",
  AND: "",
  OR: "",
  WAND: "",
};