import { useState } from "react";
import { pretty } from "../../utils/json";
import Button from "../ui/Button";
import type { RetrieveDocument } from "../../types/document";

interface Props {
  doc: RetrieveDocument;
  label?: string;
  onEdit?: () => void;
  onDelete?: () => void;
  highlights?: Record<string, string[]>;
  score?: number;
}

const COLLAPSED_LINES = 12;

export default function DocumentCard({ doc, label, onEdit, onDelete, highlights, score }: Props) {
  const [expanded, setExpanded] = useState(false);
  const [showHighlights, setShowHighlights] = useState(false);
  const id = doc.id;
  const json = pretty(doc.data);
  const isLong = json.split("\n").length > COLLAPSED_LINES;

  return (
    <article className="overflow-hidden rounded-md border border-line bg-surface">
      <header className="flex items-center justify-between gap-2 border-b border-line-soft bg-subtle px-3 py-1.5">
        <span className="min-w-0 truncate font-mono text-xs text-fg-soft">
          {label && <span className="mr-2 text-faint">{label}</span>}
          {id ?? "(no id)"}
          {score !== undefined && (
            <span className="ml-2 text-xs text-muted">
              Score: {score.toFixed(2)}
            </span>
          )}
        </span>
        <div className="flex shrink-0 gap-1">
          {onEdit && (
            <Button size="sm" variant="ghost" onClick={onEdit}>
              Edit
            </Button>
          )}
          {onDelete && (
            <Button size="sm" variant="ghost" className="text-danger-fg" onClick={onDelete}>
              Delete
            </Button>
          )}
        </div>
      </header>
      { 
      highlights && Object.keys(highlights).length > 0 && 
      (
        <div className={`flex flex-col ${showHighlights ? "gap-2" : ""} border-b border-line-soft text-xs px-3 py-1.5`}>
          <div className="flex items-center justify-start gap-2 text-xs font-mono text-muted">
            <span>Highlights</span>
            <Button size="sm" variant="ghost" onClick={() => setShowHighlights((s) => !s)}>
              {showHighlights ? "Hide" : "Show"}
            </Button>
          </div>
          <div>
            {
              showHighlights && (
                <div className="flex flex-col gap-1 pl-4">
                  {Object.entries(highlights ?? {}).map(([field, snippets]) => (
                    <div key={field} className="flex items-center gap-1">
                      <span className="font-mono text-fg-soft">{field}</span>
                      {snippets.map((snippet, i) => (
                        <pre key={i} className="overflow-x-auto px-2 py-1 font-mono text-xs leading-relaxed text-fg bg-subtle rounded-md">
                          {snippet}
                        </pre>
                      ))}
                    </div>
                  ))}
                </div>
              )
            }
          </div>
        </div>
      )}      
      <pre
        className={`overflow-x-auto px-3 py-2 font-mono text-xs leading-relaxed text-fg ${
          isLong && !expanded ? "max-h-56 overflow-y-hidden" : ""
        }`}
      >
        <h2 className="text-xs text-muted">Document</h2>
        {json}
      </pre>
      {isLong && (
        <button
          type="button"
          onClick={() => setExpanded((e) => !e)}
          className="w-full cursor-pointer border-t border-line-soft py-1 text-xs text-muted hover:bg-hover"
        >
          {expanded ? "Show less" : "Show all"}
        </button>
      )}
    </article>
  );
}
