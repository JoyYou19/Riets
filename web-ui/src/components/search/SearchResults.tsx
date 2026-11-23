import type { SearchHit } from "../../types/search";
import DocumentCard from "../documents/DocumentCard";
import EmptyState from "../ui/EmptyState";
import Spinner from "../ui/Spinner";

interface Props {
  hits: SearchHit[];
  timeTaken: string;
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
        hits.map((hit, i) => (
          <DocumentCard key={hit.id} doc={{ id: hit.id, data: hit.data }} label={`#${i + 1}`} />
        ))
      )}
    </div>
  );
}