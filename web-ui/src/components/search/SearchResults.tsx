import { getDocId, type JsonObject } from "../../utils/json";
import DocumentCard from "../documents/DocumentCard";
import EmptyState from "../ui/EmptyState";
import Spinner from "../ui/Spinner";

interface Props {
  hits: JsonObject[];
  timeTaken: string;
  /** True while a newer search is loading (old results stay visible meanwhile). */
  refreshing: boolean;
}

export default function SearchResults({ hits, timeTaken, refreshing }: Props) {
  return (
    <div className={`space-y-3 transition-opacity ${refreshing ? "opacity-60" : ""}`}>
      <p className="flex items-center gap-2 text-sm text-gray-500">
        {hits.length} result{hits.length === 1 ? "" : "s"} · {timeTaken}
        {refreshing && <Spinner size="sm" />}
      </p>
      {hits.length === 0 ? (
        <EmptyState title="No matches">Try a different query.</EmptyState>
      ) : (
        hits.map((doc, i) => <DocumentCard key={getDocId(doc) ?? i} doc={doc} label={`#${i + 1}`} />)
      )}
    </div>
  );
}
