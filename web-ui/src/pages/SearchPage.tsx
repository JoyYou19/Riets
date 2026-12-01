import { useParams, useSearchParams } from "react-router";
import SearchForm from "../components/search/SearchForm";
import SearchResults from "../components/search/SearchResults";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useSearch } from "../hooks/useSearch";
import type {QueryNode, SearchRequest} from "../types/search";
import { cleanQuery, readQuery, writeQuery } from "../utils/query";

const SEARCH_DEFAULTS = {
  docs: 10,
  offset: 0,
  wildcard_enabled: true,
} satisfies Partial<SearchRequest>;

export default function SearchPage() {
  const { name = "" } = useParams();

  // The search lives in the URL (?q=matrix or ?query={...}&docs=20), so refresh,
  // the back button and shared links all keep it.
  const [params, setParams] = useSearchParams();
  const query= readQuery(params);
  const docs = Number(params.get("docs")) || SEARCH_DEFAULTS.docs;
  const offset = Number(params.get("offset")) || SEARCH_DEFAULTS.offset;
  const wildcard_enabled = params.get("wildcard_enabled")? !SEARCH_DEFAULTS.wildcard_enabled : SEARCH_DEFAULTS.wildcard_enabled;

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
    update((next) => (n === SEARCH_DEFAULTS.docs ? next.delete("docs") : next.set("docs", String(n))));
  const setOffset = (n: number) =>
    update((next) => (n === SEARCH_DEFAULTS.offset ? next.delete("offset") : next.set("offset", String(n))));
  const setWildcardEnabled =(n: boolean) =>
    update((next) => (n === SEARCH_DEFAULTS.wildcard_enabled ? next.delete("wildcard_enabled") : next.set("wildcard_enabled", String(n))));

  // Debounce a string, not the object: readQuery returns a new object every render,
  // and useDebounce would restart its timer (and re-render) forever on an object.
  // const serialized = JSON.stringify(query);
  // const debounced = useDebounce(serialized, 300);cleanQuery(JSON.parse(debounced) as QueryNode)
  const sendQuery = cleanQuery(query);

  function withoutDefaults(req: SearchRequest): SearchRequest {
    const out: SearchRequest = { ...req };
    for (const [key, def] of Object.entries(SEARCH_DEFAULTS)) {
      const k = key as keyof typeof SEARCH_DEFAULTS;
      if (out[k] === def) delete out[k];
    }
    return out;
  }

  const search = useSearch(name, withoutDefaults({ query: sendQuery, docs, offset, wildcard_enabled }));

  return (
    <div className="space-y-6">
      <SearchForm 
        db_name={name}
        query={query} onQueryChange={setQuery}
        docs={docs} onDocsChange={setDocs} 
        offset={offset} onOffsetChange={setOffset}
        wildcardEnabled={wildcard_enabled} onWildcardEnabledChange={setWildcardEnabled}
      />

      {sendQuery === undefined ? (
        <p className="text-sm text-gray-500">
          Type a query to search <span className="font-mono">{name}</span>.
        </p>
      ) : search.isPending ? (
        <Loading label="Searching…" />
      ) : search.isError ? (
        <ErrorMessage error={search.error} prefix="Search failed" />
      ) : (
        <>
          <SearchResults
            hits={search.data.hits}
            timeTaken={search.data.timeTaken}
            refreshing={search.isFetching}
          />
        </>
      )}
    </div>
  );
}