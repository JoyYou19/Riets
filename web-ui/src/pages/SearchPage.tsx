import { useMemo } from "react";
import { useParams, useSearchParams } from "react-router";
import SearchForm from "../components/search/SearchForm";
import SearchResults from "../components/search/SearchResults";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useDebounce } from "../hooks/useDebounce";
import { useSearch } from "../hooks/useSearch";
import type { QueryNode } from "../types/search";
import { cleanQuery, readQuery, writeQuery } from "../utils/query";

const DEFAULT_DOCS = 10; // the server's default

export default function SearchPage() {
  const { name = "" } = useParams();

  // The search lives in the URL (?q=matrix or ?query={...}&docs=20), so refresh,
  // the back button and shared links all keep it.
  const [params, setParams] = useSearchParams();
  const query = readQuery(params);
  const docs = Number(params.get("docs")) || DEFAULT_DOCS;

  const update = (change: (next: URLSearchParams) => void) =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        change(next);
        return next;
      },
      { replace: true }, // no history entry per keystroke
    );

  const setQuery = (q: QueryNode) => update((next) => writeQuery(next, q));
  const setDocs = (n: number) =>
    update((next) => (n === DEFAULT_DOCS ? next.delete("docs") : next.set("docs", String(n))));

  // Debounce a string, not the object: readQuery returns a new object every render,
  // and useDebounce would restart its timer (and re-render) forever on an object.
  const serialized = JSON.stringify(query);
  const debounced = useDebounce(serialized, 300);
  const sendQuery = useMemo(() => cleanQuery(JSON.parse(debounced) as QueryNode), [debounced]);

  const search = useSearch(name, { query: sendQuery, docs });

  return (
    <div className="space-y-6">
      <SearchForm query={query} onQueryChange={setQuery} docs={docs} onDocsChange={setDocs} />

      {sendQuery === undefined ? (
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
          refreshing={search.isFetching || serialized !== debounced}
        />
      )}
    </div>
  );
}