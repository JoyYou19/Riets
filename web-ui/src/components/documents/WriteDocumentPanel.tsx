import { useState } from "react";
import { useInsertDocument, useReplaceDocument, useUpsertDocument } from "../../hooks/useDocuments";
import { parseJsonObjects, pretty, type JsonObject } from "../../utils/json";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import JsonTextarea from "../ui/JsonTextarea";
import Panel from "../ui/Panel";
import SegmentedControl from "../ui/SegmentedControl";
import SuccessMessage from "../ui/SuccessMessage";

export type WriteMode = "insert" | "upsert" | "replace";

const MODES = [
  { value: "insert", label: "Insert" },
  { value: "upsert", label: "Upsert" },
  { value: "replace", label: "Replace" },
] as const;

const HELP: Record<WriteMode, string> = {
  insert: "Adds a new document. Fails if the id already exists.",
  upsert: "Inserts the document, or replaces it if the id already exists.",
  replace: "Replaces an existing document with the same id.",
};

const PLACEHOLDER =
`[
  {
    "id": "doc-1",
    "title": "first document",
    "year": "2025",

  },
  {
    "id": "doc-2",
    "title": "second document",
    "year": "2026",
  },
]`;

interface Props {
  db: string;
  initialMode?: WriteMode;
  initialDoc?: JsonObject;
}

/**
 * Insert / upsert / replace one document from a JSON editor.
 * The parent resets it (e.g. "Edit" on a document) by changing its `key`.
 */
export default function WriteDocumentPanel({ db, initialMode = "insert", initialDoc }: Props) {
  const [mode, setMode] = useState<WriteMode>(initialMode);
  const [text, setText] = useState(initialDoc ? pretty(initialDoc) : "");
  const [result, setResult] = useState<string | null>(null);

  // Hooks can't be called conditionally, so all three exist; we use the one for the current mode.
  const insert = useInsertDocument(db);
  const upsert = useUpsertDocument(db);
  const replace = useReplaceDocument(db);
  const current = mode === "insert" ? insert : mode === "upsert" ? upsert : replace;

  const parsed = parseJsonObjects(text);
  const parseError = text.trim() && !parsed.ok ? parsed.error : undefined;

  const submit = async () => {
    if (!parsed.ok) return;
    const m = mode === "insert" ? insert : mode === "upsert" ? upsert : replace;
    try {
      await m.mutateAsync( parsed.value );
    } catch {
      setResult(`Error: ${m.error?.message || "Unknown error"}`);
    }
  };

  return (
    <Panel
      title="Write document"
      description={HELP[mode]}
      actions={
        <SegmentedControl
          label="Write mode"
          value={mode}
          options={MODES}
          onChange={(m) => {
            setMode(m);
            setResult(null);
          }}
        />
      }
    >
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <JsonTextarea
          label="Document (JSON)"
          value={text}
          onChange={(v) => {
            setText(v);
            setResult(null);
          }}
          error={parseError}
          rows={12}
          placeholder={PLACEHOLDER}
        />
        <ErrorMessage error={current.error} />
        {result && <SuccessMessage>{result}</SuccessMessage>}
        <div className="flex justify-end">
          <Button type="submit" variant="primary" disabled={!parsed.ok} loading={current.isPending}>
            {MODES.find((m) => m.value === mode)?.label}
          </Button>
        </div>
      </form>
    </Panel>
  );
}
