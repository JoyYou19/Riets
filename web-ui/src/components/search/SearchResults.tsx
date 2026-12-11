import { useState } from "react";
import { useDeleteDocuments } from "../../hooks/useDocuments";
import type { SearchHit } from "../../types/search";
import DocumentCard from "../documents/DocumentCard";
import Button from "../ui/Button";
import ConfirmDialog from "../ui/ConfirmDialog";
import EmptyState from "../ui/EmptyState";
import Spinner from "../ui/Spinner";
import type { RetrieveDocument } from "../../types/document";

interface Props {
  db: string;
  hits: SearchHit[];
  timeTaken: string;
  refreshing: boolean;
  onClear: () => void;
  onEdit: (doc: RetrieveDocument) => void;
}

export default function SearchResults({ db, hits, timeTaken, refreshing, onClear, onEdit }: Props) {
  
  const [toDelete, setToDelete] = useState<string[] | null>(null);
  const del = useDeleteDocuments(db);
  
  return (
    <div className={` transition-opacity ${refreshing ? "opacity-60" : ""}`}>
      <div className="flex justify-between mb-0.5">
        <p className="flex items-center gap-2 text-sm text-gray-500">
          {hits.length} result{hits.length === 1 ? "" : "s"} · {timeTaken}
          {refreshing && <Spinner size="sm" />}
        </p>
        <Button onClick={onClear} variant="ghost">Clear</Button>
      </div>
      <div className="space-y-3">
        {hits.length === 0 ? (
          <EmptyState title="No matches">Try a different query.</EmptyState>
        ) : (
          hits.map((hit, i) => (
            <DocumentCard 
              key={hit.id}
              doc={{ id: hit.id, data: hit.data }}
              label={`#${i + 1}`}
              highlights={hit.highlights}
              score={hit.score} 
              onDelete={()=> setToDelete([hit.id])}
              onEdit={() => onEdit({ id: hit.id, data: hit.data })}
              />
          ))
        )}
      </div>
      {toDelete && (
        <ConfirmDialog
          title={toDelete.length === 1 ? "Delete document" : `Delete ${toDelete.length} documents`}
          message={
            <>
              Delete <span className="font-mono">{toDelete.join(", ")}</span> from{" "}
              <span className="font-mono">{db}</span>? This can't be undone.
            </>
          }
          confirmLabel="Delete"
          loading={del.isPending}
          error={del.error}
          onClose={() => {
            del.reset();
            setToDelete(null);
          }}
          onConfirm={() => del.mutate( toDelete, { onSuccess: () => setToDelete(null) })}
        />
      )}
    </div>
  );
}