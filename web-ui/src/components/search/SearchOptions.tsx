import { useId, useState, type ReactNode } from "react";
import {
  SORT_MODES,
  SORT_MODIFIERS,
  SORT_ORDERS,
  type FilterValue,
  type Filters,
  type Highlight,
  type HighlightOptions,
  type LeafQuery,
  type Sort,
  type SortField,
} from "../../types/search";
import Button from "../ui/Button";
import type { FieldType } from "../../types/database";


const fieldsOfKind = (all: Record<string, FieldType>, ...kinds: FieldType[]) =>
  Object.keys(all)
    .filter((f) => kinds.includes(all[f]))
    .sort();


function renameKey<V>(obj: Record<string, V>, from: string, to: string): Record<string, V> {
  return Object.fromEntries(Object.entries(obj).map(([k, v]) => [k === from ? to : k, v]));
}
function withoutKey<V>(obj: Record<string, V>, key: string): Record<string, V> {
  const { [key]: _removed, ...rest } = obj;
  return rest;
}


interface Props {
  allFields: Record<string, FieldType>;
  filters: Filters;
  onFiltersChange: (f: Filters) => void;
  searchFields: string[];
  onSearchFieldsChange: (f: string[]) => void;
  returnFields: Record<string, boolean>;
  onReturnFieldsChange: (r: Record<string, boolean>) => void;
  sort: Sort;
  onSortChange: (s: Sort) => void;
  highlight: Highlight;
  onHighlightChange: (h: Highlight) => void;
  wildcardEnabled: boolean;
  onWildcardEnabledChange: (w: boolean) => void;
}

const inputClass =
  "rounded-md border border-gray-300 bg-white px-2 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500";

export default function SearchOptions(props: Props) {
  const { allFields } = props;
  const noFields = Object.keys(allFields).length === 0;

  return (
    <div className="space-y-3">
      {noFields && (
        <p className="text-sm text-gray-500">No fields yet. Field pickers fill in once the database has documents.</p>
      )}

      <Section title="Filters" hint="Every result must meet all of these.">
        <FilterEditor allFields={allFields} filters={props.filters} onChange={props.onFiltersChange} />
      </Section>

      <Section title="Search in" hint="Fields the query runs against. None picked = every searchable field.">
        <FieldChips
          label="Search fields"
          fields={fieldsOfKind(allFields, "text", "int", "float", "date", "id", "id_auto", "struct", "bool")}
          selected={props.searchFields}
          onChange={props.onSearchFieldsChange}
        />
      </Section>

      <Section title="Return fields" hint="Fields each result includes. Overwrites the policy list field settings.">
        <div className="space-y-2">
          <label className="mb-1 block text-xs text-gray-700 text-mono">List true:</label>
          <FieldChips
            label="List fields"
            fields={Object.keys(allFields).sort()}
            selected={Object.keys(props.returnFields).filter((f) => props.returnFields[f])}
            onChange={(list) => {  
              const next = { ...props.returnFields };
              const selected = new Set(list);
              for (const field of Object.keys(next)) {
                if (next[field] === true && !selected.has(field)) {
                  delete next[field];
                }
              }
              for (const field of list) {
                next[field] = true;
              }
              props.onReturnFieldsChange(next);
            }}
          />
          <label className="mb-1 block text-xs text-gray-700 text-mono">List false:</label>
          <FieldChips
            label="List not fields"
            fields={Object.keys(allFields).sort()}
            selected={Object.keys(props.returnFields).filter((f) => !props.returnFields[f])}
            onChange={(list) => {
              const next = { ...props.returnFields };
              const selected = new Set(list);
              for (const field of Object.keys(next)) {
                if (next[field] === false && !selected.has(field)) {
                  delete next[field];
                }
              }
              for (const field of list) {
                next[field] = false;
              }
              props.onReturnFieldsChange(next);
            }}
          />
        </div>
      </Section>

      <Section title="Sort" hint="Number and true/false fields only.">
        <SortEditor allFields={allFields} sort={props.sort} onChange={props.onSortChange} />
      </Section>

      <Section title="Highlight" hint="Mark matched words in text fields.">
        <HighlightEditor
          allFields={allFields}
          searchFields={props.searchFields}
          highlight={props.highlight}
          onChange={props.onHighlightChange}
        />
      </Section>

      <Section title="Other">
        <label className="flex items-center gap-2 text-sm text-gray-700">
          <input
            type="checkbox"
            className="size-4 accent-blue-600"
            checked={props.wildcardEnabled}
            onChange={(e) => props.onWildcardEnabledChange(e.target.checked)}
          />
          Wildcards (<code className="text-xs">*</code> <code className="text-xs">?</code>{" "}
          <code className="text-xs">[..]</code> in query words)
        </label>
      </Section>
    </div>
  );
}

function Section({ title, hint, children }: { title: string; hint?: string; children: ReactNode }) {
  return (
    <section className="rounded-lg border border-gray-200 bg-white p-3">
      <h3 className="text-sm font-semibold text-gray-900">{title}</h3>
      {hint && <p className="mb-2 text-xs text-gray-500">{hint}</p>}
      {children}
    </section>
  );
}


function CommitInput({
  value,
  onCommit,
  className = "",
  ...rest
}: {
  value: string;
  onCommit: (v: string) => void;
  className?: string;
  placeholder?: string;
  "aria-label": string;
  "aria-invalid"?: boolean;
  title?: string;
}) {
  const [text, setText] = useState(value);
  const [prev, setPrev] = useState(value);
  if (value !== prev) {
    // value changed from outside (URL, back button) → show it
    setPrev(value);
    setText(value);
  }
  const commit = () => {
    if (text !== value) onCommit(text);
  };
  return (
    <input
      {...rest}
      value={text}
      onChange={(e) => setText(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault(); // don't submit the surrounding form with a stale value
          commit();
        }
      }}
      className={`${inputClass} ${className}`}
    />
  );
}

function FieldSelect({
  value,
  options,
  onChange,
  label,
}: {
  value: string;
  options: string[];
  onChange: (f: string) => void;
  label: string;
}) {
  // keep the current value selectable even if it's not in the list (e.g. from a shared URL)
  const all = options.includes(value) || !value ? options : [value, ...options];
  return (
    <select aria-label={label} value={value} onChange={(e) => onChange(e.target.value)} className={`${inputClass} w-40`}>
      {all.map((f) => (
        <option key={f} value={f}>
          {f}
        </option>
      ))}
    </select>
  );
}

// ---------------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------------

type TextMatch = "words" | "exact" | "fuzzy" | "phrase";
const TEXT_MATCHES: { value: TextMatch; label: string }[] = [
  { value: "words", label: "all words" },
  { value: "exact", label: "exact" },
  { value: "fuzzy", label: "fuzzy" },
  { value: "phrase", label: "phrase" },
];

/** Reads a text filter as (match type, text). Anything else (same_element, range objects) → null. */
function readTextFilter(v: FilterValue): { match: TextMatch; text: string } | null {
  if (typeof v === "string") return { match: "words", text: v };
  if (typeof v !== "object" || v === null) return null;
  if ("exact" in v) return { match: "exact", text: v.exact };
  if ("phrase" in v) return { match: "phrase", text: v.phrase };
  if ("fuzzy" in v) return { match: "fuzzy", text: typeof v.fuzzy === "string" ? v.fuzzy : v.fuzzy.value };
  return null;
}

function makeTextFilter(match: TextMatch, text: string): FilterValue {
  switch (match) {
    case "words":
      return text;
    case "exact":
      return { exact: text } satisfies LeafQuery;
    case "fuzzy":
      return { fuzzy: text } satisfies LeafQuery;
    case "phrase":
      return { phrase: text } satisfies LeafQuery;
  }
}

/** a..b, >=a, >a, <=a, <a, =a, a  (a, b numbers) */
const RANGE_RE = /^\s*(?:-?\d+(?:\.\d+)?\s*\.\.\s*-?\d+(?:\.\d+)?|(?:>=|<=|>|<|=)?\s*-?\d+(?:\.\d+)?)\s*$/;

function defaultFilterFor(kind: FieldType): FilterValue {
  return kind === "bool" ? true : "";
}

function FilterEditor({
  allFields,
  filters,
  onChange,
}: {
  allFields: Record<string, FieldType>;
  filters: Filters;
  onChange: (f: Filters) => void;
}) {
  const entries = Object.entries(filters);
  const fieldNames = Object.keys(allFields).sort();
  const unused = fieldNames.filter((f) => !(f in filters));

  return (
    <div className="space-y-2">
      {entries.map(([field, value]) => (
        <FilterRow
          key={field}
          field={field}
          value={value}
          kind={(allFields[field])}
          // a field can't appear twice, so offer only unused fields plus this one
          fieldOptions={[field, ...unused].sort()}
          onFieldChange={(next) =>
            onChange({ ...renameKey(filters, field, next), [next]: defaultFilterFor(allFields[next]) })
          }
          onValueChange={(v) => onChange({ ...filters, [field]: v })}
          onRemove={() => onChange(withoutKey(filters, field))}
        />
      ))}
      {entries.length === 0 && <p className="text-xs text-gray-500">No filters.</p>}
      <Button
        size="sm"
        variant="ghost"
        className="text-blue-700"
        disabled={unused.length === 0}
        onClick={() => {
          const f = unused[0];
          onChange({ ...filters, [f]: defaultFilterFor(allFields[f]) });
        }}
      >
        + Add filter
      </Button>
    </div>
  );
}

function FilterRow({
  field,
  value,
  kind,
  fieldOptions,
  onFieldChange,
  onValueChange,
  onRemove,
}: {
  field: string;
  value: FilterValue;
  kind: FieldType;
  fieldOptions: string[];
  onFieldChange: (f: string) => void;
  onValueChange: (v: FilterValue) => void;
  onRemove: () => void;
}) {
  const text = readTextFilter(value);

  let editor: ReactNode;
  if (kind === "bool") {
    editor = (
      <select
        aria-label={`${field} value`}
        value={value === false ? "false" : "true"}
        onChange={(e) => onValueChange(e.target.value === "true")}
        className={`${inputClass} w-28`}
      >
        <option value="true">is true</option>
        <option value="false">is false</option>
      </select>
    );
  } else if (kind === "int" || kind === "float") {
    const shown = typeof value === "number" ? String(value) : typeof value === "string" ? value : "";
    const invalid = shown.trim() !== "" && !RANGE_RE.test(shown);
    editor = (
      <>
        <CommitInput
          aria-label={`${field} value or range`}
          aria-invalid={invalid}
          value={shown}
          // a plain number is sent as a JSON number, anything else (">=1990", "1990..1995") as a string
          onCommit={(t) => onValueChange(/^\s*-?\d+(\.\d+)?\s*$/.test(t) ? Number(t) : t.trim())}
          placeholder="2000, >=1990, 1990..1995"
          className={`w-48 font-mono ${invalid ? "border-red-400" : ""}`}
          title="a..b (inclusive), >=a, >a, <=a, <a, or an exact number"
        />
        {invalid && <span className="text-xs text-red-600">not a number or range</span>}
      </>
    );
  } else if (text) {
    editor = (
      <>
        <select
          aria-label={`${field} match type`}
          value={text.match}
          onChange={(e) => {
            const m = TEXT_MATCHES.find((x) => x.value === e.target.value);
            if (m) onValueChange(makeTextFilter(m.value, text.text));
          }}
          className={`${inputClass} w-28`}
        >
          {TEXT_MATCHES.map((m) => (
            <option key={m.value} value={m.value}>
              {m.label}
            </option>
          ))}
        </select>
        <CommitInput
          aria-label={`${field} text`}
          value={text.text}
          onCommit={(t) => onValueChange(makeTextFilter(text.match, t))}
          placeholder="Drama"
          className="min-w-32 flex-1 font-mono"
        />
      </>
    );
  } else {
    // same_element, explicit { range }, or anything else from a shared URL: keep it, show it read-only
    editor = (
      <code className="min-w-0 flex-1 truncate rounded bg-gray-50 px-2 py-1 text-xs text-gray-600" title={JSON.stringify(value)}>
        {JSON.stringify(value)}
      </code>
    );
  }

  return (
    <div className="flex flex-wrap items-center gap-2">
      <FieldSelect label="Filter field" value={field} options={fieldOptions} onChange={onFieldChange} />
      {editor}
      <Button size="sm" variant="ghost" onClick={onRemove} aria-label={`Remove ${field} filter`} title="Remove">
        ✕
      </Button>
    </div>
  );
}

function FieldChips({
  label,
  fields,
  selected,
  onChange,
}: {
  label: string;
  fields: string[];
  selected: string[];
  onChange: (list: string[]) => void;
}) {
  const all = [...new Set([...fields, ...selected])];
  if (all.length === 0) return <p className="text-xs text-gray-500">No fields available.</p>;

  const toggle = (f: string) =>
    onChange(selected.includes(f) ? selected.filter((x) => x !== f) : all.filter((x) => x === f || selected.includes(x)));

  return (
    <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label={label}>
      
      {all.map((f) => {
        const on = selected.includes(f);
        return (
          <label
            key={f}
            className={`cursor-pointer select-none rounded-full border px-2.5 py-0.5 font-mono text-xs has-focus-visible-ring-2 has-focus-visible-ring-blue-500 ${
              on ? "border-blue-600 bg-blue-50 text-blue-700" : "border-gray-300 text-gray-600 hover:bg-gray-50"
            }`}
          >
            <input type="checkbox" className="sr-only" checked={on} onChange={() => toggle(f)} />
            {f}
          </label>
        );
      })}
      {selected.length > 0 && (
        <Button size="sm" variant="ghost" onClick={() => onChange([])}>
          Clear
        </Button>
      )}
      {selected.length < fields.length && (
        <Button size="sm" variant="ghost" onClick={() => onChange(fields)}>
          Select all
        </Button>
      )}
    </div>
  );
}

function SortEditor({
  allFields,
  sort,
  onChange,
}: {
  allFields: Record<string, FieldType>;
  sort: Sort;
  onChange: (s: Sort) => void;
}) {
  const id = useId();
  const mode = sort.mode ?? "blend";
  const fields = sort.fields ?? {};
  const entries = Object.entries(fields);
  const sortable = fieldsOfKind(allFields, "int", "float", "bool");
  const unused = sortable.filter((f) => !(f in fields));

  const setFields = (next: Record<string, SortField>) => onChange({ ...sort, fields: next });

  // blend: ratios share 100 with relevance; a lone field without a ratio counts as 40
  const ratioSum = entries.reduce((sum, [, f]) => sum + (f.ratio ?? (entries.length === 1 ? 40 : 0)), 0);

  return (
    <div className="space-y-2">
      <div className="flex items-center gap-2">
        <label htmlFor={`${id}-mode`} className="text-sm text-gray-700">
          Mode
        </label>
        <select
          id={`${id}-mode`}
          value={mode}
          onChange={(e) => {
            const m = SORT_MODES.find((x) => x === e.target.value);
            if (m) onChange({ ...sort, mode: m === "blend" ? undefined : m });
          }}
          className={`${inputClass} w-28`}
        >
          {SORT_MODES.map((m) => (
            <option key={m} value={m}>
              {m}
            </option>
          ))}
        </select>
        <span className="text-xs text-gray-500">
          {mode === "blend"
            ? "Mix field values with relevance by ratio."
            : "Sort by fields in this order, then relevance."}
        </span>
      </div>

      {entries.map(([field, opts], i) => (
        <div key={field} className="flex flex-wrap items-center gap-2">
          {mode === "strict" && <span className="w-4 text-right text-xs text-gray-400">{i + 1}.</span>}
          <FieldSelect
            label="Sort field"
            value={field}
            options={[field, ...unused].sort()}
            onChange={(next) => setFields(renameKey(fields, field, next))}
          />
          <select
            aria-label={`${field} order`}
            value={opts.order ?? "desc"}
            onChange={(e) => {
              const o = SORT_ORDERS.find((x) => x === e.target.value);
              if (o) setFields({ ...fields, [field]: { ...opts, order: o === "desc" ? undefined : o } });
            }}
            className={`${inputClass} w-28`}
          >
            <option value="desc">high → low</option>
            <option value="asc">low → high</option>
          </select>
          <select
            aria-label={`${field} modifier`}
            value={opts.modifier ?? "none"}
            onChange={(e) => {
              const m = SORT_MODIFIERS.find((x) => x === e.target.value);
              if (m) setFields({ ...fields, [field]: { ...opts, modifier: m === "none" ? undefined : m } });
            }}
            className={`${inputClass} w-24`}
            title="Compress skewed values (views, pagerank) before sorting"
          >
            {SORT_MODIFIERS.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </select>
          {mode === "blend" && (
            <label className="flex items-center gap-1 text-xs text-gray-600">
              ratio
              <input
                type="number"
                min={0}
                max={100}
                value={opts.ratio ?? ""}
                placeholder={entries.length === 1 ? "40" : ""}
                onChange={(e) => {
                  const n = e.target.valueAsNumber;
                  setFields({ ...fields, [field]: { ...opts, ratio: Number.isNaN(n) ? undefined : n } });
                }}
                className={`${inputClass} w-16`}
              />
            </label>
          )}
          <Button
            size="sm"
            variant="ghost"
            onClick={() => setFields(withoutKey(fields, field))}
            aria-label={`Remove ${field} from sort`}
            title="Remove"
          >
            ✕
          </Button>
        </div>
      ))}

      {mode === "blend" && ratioSum > 100 && (
        <p className="text-xs text-red-600">Ratios add up to {ratioSum}. They must total 100 or less.</p>
      )}
      {entries.length === 0 && <p className="text-xs text-gray-500">Sorted by relevance.</p>}
      <Button
        size="sm"
        variant="ghost"
        className="text-blue-700"
        disabled={unused.length === 0}
        onClick={() => setFields({ ...fields, [unused[0]]: {} })}
      >
        + Add sort field
      </Button>
    </div>
  );
}

// ---------------------------------------------------------------------------------
// Highlight
// ---------------------------------------------------------------------------------

const KEY_LABELS: Record<string, string> = { "*": "every searched field", $auto: "best matching fields" };

function HighlightEditor({
  allFields,
  searchFields,
  highlight,
  onChange,
}: {
  allFields: Record<string, FieldType>;
  searchFields: string[];
  highlight: Highlight;
  onChange: (h: Highlight) => void;
}) {
  // Highlight.fields is Partial<...>, so values are typed "maybe undefined"; the editor never stores undefined
  const fields = (highlight.fields ?? {}) as Record<string, HighlightOptions>;
  const entries = Object.entries(fields);
  const keys = ["*", "$auto", ...fieldsOfKind(allFields, "text")];
  const unused = keys.filter((k) => !(k in fields));

  const setFields = (next: Record<string, HighlightOptions>) => onChange({ ...highlight, fields: next });
  const setOpt = (key: string, opts: HighlightOptions, patch: Partial<HighlightOptions>) => {
    const merged: HighlightOptions = { ...opts, ...patch };
    // drop options set back to their default so they don't clutter the request
    (Object.keys(merged) as (keyof HighlightOptions)[]).forEach((k) => merged[k] === undefined && delete merged[k]);
    setFields({ ...fields, [key]: merged });
  };

  return (
    <div className="space-y-2">
      {entries.map(([key, opts]) => {
        // an explicit field that the query doesn't search makes the whole search fail
        const notSearched = key !== "*" && key !== "$auto" && searchFields.length > 0 && !searchFields.includes(key);
        return (
          <div key={key} className="space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <select
                aria-label="Highlight field"
                value={key}
                onChange={(e) => setFields(renameKey(fields, key, e.target.value))}
                className={`${inputClass} w-48`}
              >
                {[key, ...unused].map((k) => (
                  <option key={k} value={k}>
                    {KEY_LABELS[k] ?? k}
                  </option>
                ))}
              </select>
              <label className="flex items-center gap-1 text-xs text-gray-600">
                fragments
                <input
                  type="number"
                  min={0}
                  value={opts.number_of_fragments ?? ""}
                  placeholder="3"
                  onChange={(e) => {
                    const n = e.target.valueAsNumber;
                    setOpt(key, opts, { number_of_fragments: Number.isNaN(n) || n === 3 ? undefined : n });
                  }}
                  className={`${inputClass} w-16`}
                />
              </label>
              <label className="flex items-center gap-1 text-xs text-gray-600">
                size
                <input
                  type="number"
                  min={1}
                  value={opts.fragment_size ?? ""}
                  placeholder="150"
                  onChange={(e) => {
                    const n = e.target.valueAsNumber;
                    setOpt(key, opts, { fragment_size: Number.isNaN(n) || n === 150 ? undefined : n });
                  }}
                  className={`${inputClass} w-20`}
                  title="Max bytes per fragment"
                />
              </label>
              <label className="flex items-center gap-1 text-xs text-gray-600">
                <input
                  type="checkbox"
                  className="size-4 accent-blue-600"
                  checked={opts.sentence ?? false}
                  onChange={(e) => setOpt(key, opts, { sentence: e.target.checked || undefined })}
                />
                whole sentences
              </label>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => setFields(withoutKey(fields, key))}
                aria-label={`Stop highlighting ${key}`}
                title="Remove"
              >
                ✕
              </Button>
            </div>
            {notSearched && (
              <p className="text-xs text-amber-700">
                {key} isn't in "Search in", so the search will fail. Add it there or use "every searched field".
              </p>
            )}
          </div>
        );
      })}
      {entries.length === 0 && <p className="text-xs text-gray-500">No highlighting.</p>}
      <Button
        size="sm"
        variant="ghost"
        className="text-blue-700"
        disabled={unused.length === 0}
        onClick={() => setFields({ ...fields, [unused[0]]: {} })}
      >
        + Add highlight
      </Button>
    </div>
  );
}