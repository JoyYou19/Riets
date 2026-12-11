import { useNavigate, useParams, useSearchParams } from "react-router";
import SearchForm from "../components/search/SearchForm";
import SearchResults from "../components/search/SearchResults";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useSearch } from "../hooks/useSearch";
import type {QueryNode, SearchRequest, Filters, Highlight, Sort } from "../types/search";
import { cleanQuery, readQuery, writeQuery } from "../utils/query";
import { useAllFields } from "../hooks/useDatabases";
import { useMemo, useState } from "react";
import { cleanHighlight, cleanSort, isEmptyJson, parseJson, writeJson } from "../utils/urlJson";
import type { RetrieveDocument } from "../types/document";


const SEARCH_DEFAULTS = {
  docs: 10,
  offset: 0,
  wildcard_enabled: true,
} satisfies Partial<SearchRequest>;

export default function SearchPage() {
  const [resultsCleared, setResultsCleared] = useState(false);
  
  const { name = "" } = useParams();

  const [params, setParams] = useSearchParams();
  const query= readQuery(params);
  const docs = Number(params.get("docs")) || SEARCH_DEFAULTS.docs;
  const offset = Number(params.get("offset")) || SEARCH_DEFAULTS.offset;
  const wildcard_enabled = params.get("wildcard_enabled")? !SEARCH_DEFAULTS.wildcard_enabled : SEARCH_DEFAULTS.wildcard_enabled;
  const filtersRaw = params.get("filters");
  const searchFieldsRaw = params.get("search_fields");
  const returnFieldsRaw = params.get("return_fields");
  const sortRaw = params.get("sort");
  const highlightRaw = params.get("highlight");

  const filters = useMemo(() => parseJson<Filters>(filtersRaw, {}), [filtersRaw]);
  const searchFields = useMemo(() => parseJson<string[]>(searchFieldsRaw, []), [searchFieldsRaw]);
  const returnFields = useMemo(() => parseJson<Record<string, boolean>>(returnFieldsRaw, {}), [returnFieldsRaw]);
  const sort = useMemo(() => parseJson<Sort>(sortRaw, {}), [sortRaw]);
  const highlight = useMemo(() => parseJson<Highlight>(highlightRaw, { fields: {} }), [highlightRaw]);

  const update = (change: (next: URLSearchParams) => void) =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        change(next);
        return next;
      },
      { replace: true }, // no history entry per keystroke
    );

  const setJson = (key: string, value: unknown, resetOffset: boolean) =>
    update((next) => {
      writeJson(next, key, value);
      if (resetOffset) next.delete("offset");
  });

  const setQuery = (q: QueryNode) => update((next) => writeQuery(next, q));
  const setDocs = (n: number) =>
    update((next) => (n === SEARCH_DEFAULTS.docs ? next.delete("docs") : next.set("docs", String(n))));
  const setOffset = (n: number) =>
    update((next) => (n === SEARCH_DEFAULTS.offset ? next.delete("offset") : next.set("offset", String(n))));
  const setWildcardEnabled =(n: boolean) =>
    update((next) => (n === SEARCH_DEFAULTS.wildcard_enabled ? next.delete("wildcard_enabled") : next.set("wildcard_enabled", String(n))));
  
  const setFilters = (f: Filters) => setJson("filters", f, true);
  const setSearchFields = (f: string[]) => setJson("search_fields", f, true);
  const setSort = (s: Sort) => setJson("sort", (s.mode === "strict" ? s : cleanSort(s)), true);
  const setReturnFields = (r: Record<string, boolean>) => setJson("return_fields", r, false);
  const setHighlight = (h: Highlight) => setJson("highlight", cleanHighlight(h), false);

  const sendQuery = cleanQuery(query);

  const request: SearchRequest = {
    query: sendQuery,
    docs,
    offset,
    wildcard_enabled: wildcard_enabled,
    filters: isEmptyJson(filters) ? undefined : filters,
    search_fields: searchFields.length ? searchFields : undefined,
    return_fields: isEmptyJson(returnFields) ? undefined : returnFields,
    sort: cleanSort(sort),
    highlight: cleanHighlight(highlight),
  };
  const search = useSearch(name, request);
  const AllFields = useAllFields(name);

  const navigate = useNavigate();

  const editDocument = (doc: RetrieveDocument) => {
    navigate(`/databases/${encodeURIComponent(name)}/documents`, {
      state: {
        mode: "replace",
        doc: doc.data,
        doc_id: doc.id,
      },
    });
  };

  return (
    <div className="space-y-6">
      <SearchForm 
        onReset={() => setParams(new URLSearchParams(), { replace: true })}
        onSubmit={() => setResultsCleared(false)}
        all_fields={AllFields.isPending ? {} : AllFields.isError ? {} : AllFields.data}
        db_name={name}
        query={query} onQueryChange={setQuery}
        docs={docs} onDocsChange={setDocs} 
        offset={offset} onOffsetChange={setOffset}
        wildcardEnabled={wildcard_enabled} onWildcardEnabledChange={setWildcardEnabled}
        filters={filters} onFiltersChange={setFilters}
        searchFields={searchFields} onSearchFieldsChange={setSearchFields}
        returnFields={returnFields} onReturnFieldsChange={setReturnFields}
        sort={sort} onSortChange={setSort}
        highlight={highlight} onHighlightChange={setHighlight}
      />

      {sendQuery === undefined || resultsCleared ? (
        <p className="text-sm text-gray-500">
          Create and search a query to see results from <span className="font-mono">{name}</span>.
        </p>
      ) : search.isPending ? (
        <Loading label="Searching…" />
      ) : search.isError ? (
        <ErrorMessage error={search.error} prefix="Search failed" />
      ) : (
        <>
          <SearchResults
            db={name}
            onClear={() => setResultsCleared(true)}
            onEdit={editDocument}
            hits={search.data.hits}
            timeTaken={search.data.timeTaken}
            refreshing={search.isFetching}
          />
        </>
      )}
    </div>
  );
}