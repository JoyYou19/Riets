interface Props {
  query: string;
  onQueryChange: (q: string) => void;
  docs: number;
  onDocsChange: (n: number) => void;
  sortMode: string;
  onSortModeChange: (mode: string) => void;
}

const DOC_COUNTS = [10, 20, 50, 100];

const fieldClass =
  "rounded-md border border-gray-300 bg-white px-3 py-2 text-sm outline-none focus:ring-2 focus:ring-blue-500";

/** Purely presentational: it holds no state, the page owns the values. */
export default function SearchForm({ query, onQueryChange, docs, onDocsChange, sortMode, onSortModeChange }: Props) {
  return (
    <div className="flex flex-wrap items-end gap-3">
      <div className="min-w-64 flex-1">
        <label htmlFor="search-query" className="mb-1 block text-sm font-medium text-gray-700">
          Query
        </label>
        <input
          id="search-query"
          type="search"
          value={query}
          onChange={(e) => onQueryChange(e.target.value)}
          placeholder="Search…"
          autoFocus
          className={`w-full font-mono ${fieldClass}`}
        />
      </div>
      <div>
        <label htmlFor="search-docs" className="mb-1 block text-sm font-medium text-gray-700">
          Results
        </label>
        <select
          id="search-docs"
          value={docs}
          onChange={(e) => onDocsChange(Number(e.target.value))}
          className={fieldClass}
        >
          {DOC_COUNTS.map((n) => (
            <option key={n} value={n}>
              {n}
            </option>
          ))}
        </select>
      </div>
      <div>
        <label htmlFor="search-sort" className="mb-1 block text-sm font-medium text-gray-700">
          Sort mode
        </label>
        <select
          id="search-sort"
          value={sortMode}
          onChange={(e) => onSortModeChange(e.target.value)}
          className={`w-36 font-mono ${fieldClass}`}
        >
          <option value="blend">Blend</option>
          <option value="strict">Strict</option>
        </select>
      </div>
    </div>
  );
}
