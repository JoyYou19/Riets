import { useState } from "react";
import { useParams, useSearchParams } from "react-router";
import SearchForm from "../components/search/SearchForm";
import SearchResults from "../components/search/SearchResults";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useDebounce } from "../hooks/useDebounce";
import { useSearch } from "../hooks/useSearch";

// NOTE: replace with a sort mode your server accepts.
const DEFAULT_SORT_MODE = "blend";
const DEFAULT_DOCS = 20;

export default function SearchPage() {
  const { name = "" } = useParams();

  // The query and result count live in the URL (?q=...&docs=50), so refresh,
  // the back button and shared links all keep the search.
  const [params, setParams] = useSearchParams();
  const query = params.get("q") ?? "";
  const docs = Number(params.get("docs")) || DEFAULT_DOCS;
  const [sortMode, setSortMode] = useState(DEFAULT_SORT_MODE);

  const updateParams = (changes: Record<string, string>) =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        for (const [k, v] of Object.entries(changes)) {
          if (v) next.set(k, v);
          else next.delete(k);
        }
        return next;
      },
      { replace: true }, // don't add a history entry per keystroke
    );

  // Wait until typing pauses before searching.
  const debouncedQuery = useDebounce(query, 300);
  const search = useSearch(name, {
    query: debouncedQuery,
    docs,
    sort: { mode: sortMode, fields: {} },
  });

  return (
    <div className="space-y-6">
      <SearchForm
        query={query}
        onQueryChange={(q) => updateParams({ q })}
        docs={docs}
        onDocsChange={(n) => updateParams({ docs: n === DEFAULT_DOCS ? "" : String(n) })}
        sortMode={sortMode}
        onSortModeChange={setSortMode}
      />

      {!debouncedQuery.trim() ? (
        <p className="text-sm text-gray-500">
          Type a query to search <span className="font-mono">{name}</span>.
        </p>
      ) : search.isPending ? (
        <Loading label="Searching…" />
      ) : search.isError ? (
        <ErrorMessage error={search.error} prefix="Search failed" />
      ) : (
        <SearchResults
          hits={search.data.hits}
          timeTaken={search.data.timeTaken}
          refreshing={search.isFetching || query !== debouncedQuery}
        />
      )}
    </div>
  );
}
