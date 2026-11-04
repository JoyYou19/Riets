import { useState } from "react";
import { useDeleteDocuments, useRetrieveDocuments } from "../../hooks/useDocuments";
import { getDocId, parseIds, type JsonObject } from "../../utils/json";
import Button from "../ui/Button";
import ConfirmDialog from "../ui/ConfirmDialog";
import ErrorMessage from "../ui/ErrorMessage";
import Loading from "../ui/Loading";
import Panel from "../ui/Panel";
import DocumentCard from "./DocumentCard";

interface Props {
  db: string;
  onEdit: (doc: JsonObject) => void;
}

/** Fetch documents by id, then edit or delete them. */
export default function RetrievePanel({ db, onEdit }: Props) {
  const [input, setInput] = useState("");
  const [ids, setIds] = useState<string[]>([]); // what was last submitted → drives the query
  const [toDelete, setToDelete] = useState<string[] | null>(null);

  const retrieve = useRetrieveDocuments(db, ids);
  const del = useDeleteDocuments(db);

  const documents = retrieve.data?.documents ?? [];
  const foundIds = documents.map(getDocId).filter((id): id is string => id !== undefined);

  return (
    <Panel
      title="Retrieve documents"
      description="Look up documents by id."
      actions={
        foundIds.length > 1 && (
          <Button size="sm" variant="ghost" className="text-red-600" onClick={() => setToDelete(foundIds)}>
            Delete all {foundIds.length}
          </Button>
        )
      }
    >
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          setIds(parseIds(input));
        }}
      >
        <input
          aria-label="Document ids"
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder="book-1, book-2"
          className="min-w-0 flex-1 rounded-md border border-gray-300 bg-white px-3 py-1.5 font-mono text-sm outline-none focus:ring-2 focus:ring-blue-500"
        />
        <Button type="submit" variant="primary" disabled={parseIds(input).length === 0}>
          Retrieve
        </Button>
      </form>

      <div className="mt-4 space-y-3">
        {ids.length === 0 ? (
          <p className="text-sm text-gray-500">Enter one or more ids, separated by commas or spaces.</p>
        ) : retrieve.isPending ? (
          <Loading />
        ) : retrieve.isError ? (
          <ErrorMessage error={retrieve.error} />
        ) : (
          <>
            {documents.map((doc, i) => {
              const id = getDocId(doc);
              return (
                <DocumentCard
                  key={id ?? i}
                  doc={doc}
                  onEdit={() => onEdit(doc)}
                  onDelete={id ? () => setToDelete([id]) : undefined}
                />
              );
            })}
            <IdList label="Not found" ids={retrieve.data.not_found} />
            {/* <IdList label="Skipped" ids={retrieve.data.skipped_ids} /> */}
          </>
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
          // On success the hook invalidates this database's queries, so the list above
          // refetches by itself and the deleted ids move to "Not found".
          onConfirm={() => del.mutate({ ids: toDelete }, { onSuccess: () => setToDelete(null) })}
        />
      )}
    </Panel>
  );
}

function IdList({ label, ids }: { label: string; ids: string[] }) {
  if (ids.length === 0) return null;
  return (
    <p className="text-sm text-gray-500">
      {label}: <span className="font-mono text-gray-700">{ids.join(", ")}</span>
    </p>
  );
}
