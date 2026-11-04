import { useState } from "react";
import { getDocId, pretty, type JsonObject } from "../../utils/json";
import Button from "../ui/Button";

interface Props {
  doc: JsonObject;
  /** Shown before the id, e.g. "#3" for search results. */
  label?: string;
  onEdit?: () => void;
  onDelete?: () => void;
}

const COLLAPSED_LINES = 12;

/** One document as pretty-printed JSON. Long documents are collapsed with a "Show all" toggle. */
export default function DocumentCard({ doc, label, onEdit, onDelete }: Props) {
  const [expanded, setExpanded] = useState(false);
  const id = getDocId(doc);
  const json = pretty(doc);
  const isLong = json.split("\n").length > COLLAPSED_LINES;

  return (
    <article className="overflow-hidden rounded-md border border-gray-200 bg-white">
      <header className="flex items-center justify-between gap-2 border-b border-gray-100 bg-gray-50 px-3 py-1.5">
        <span className="min-w-0 truncate font-mono text-xs text-gray-600">
          {label && <span className="mr-2 text-gray-400">{label}</span>}
          {id ?? "(no id)"}
        </span>
        <div className="flex shrink-0 gap-1">
          {onEdit && (
            <Button size="sm" variant="ghost" onClick={onEdit}>
              Edit
            </Button>
          )}
          {onDelete && (
            <Button size="sm" variant="ghost" className="text-red-600" onClick={onDelete}>
              Delete
            </Button>
          )}
        </div>
      </header>
      <pre
        className={`overflow-x-auto px-3 py-2 font-mono text-xs leading-relaxed text-gray-800 ${
          isLong && !expanded ? "max-h-56 overflow-y-hidden" : ""
        }`}
      >
        {json}
      </pre>
      {isLong && (
        <button
          type="button"
          onClick={() => setExpanded((e) => !e)}
          className="w-full cursor-pointer border-t border-gray-100 py-1 text-xs text-gray-500 hover:bg-gray-50"
        >
          {expanded ? "Show less" : "Show all"}
        </button>
      )}
    </article>
  );
}
