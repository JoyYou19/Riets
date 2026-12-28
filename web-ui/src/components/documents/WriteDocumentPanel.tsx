import { useState } from "react";
import { useInsertDocument, useReplaceDocument, useUpsertDocument } from "../../hooks/useDocuments";
import { ApiError } from "../../api/client";
import { parseJsonObjects, pretty, type JsonObject } from "../../utils/json";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import JsonTextarea from "../ui/JsonTextarea";
import Panel from "../ui/Panel";
import SegmentedControl from "../ui/SegmentedControl";
import SuccessMessage from "../ui/SuccessMessage";
import { useAllFields } from "../../hooks/useDatabases";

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

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null;

function getFailedDocumentsMessage(error: unknown): string | null {
  if (!(error instanceof ApiError) || !isRecord(error.responseBody)) return null;

  const data = error.responseBody.data;
  if (!isRecord(data) || typeof data.failed !== "number" || data.failed <= 0) return null;

  const results = Array.isArray(data.results)
    ? data.results.filter(
        (result): result is { id: string; message: string } =>
          isRecord(result) && typeof result.id === "string" && typeof result.message === "string",
      )
    : [];
  return results.length > 0
    ? `Failed documents:${results.map((res) => ` id: ${res.id}(${res.message})`).join("")}`
    : `Failed documents: ${data.failed}`;
}

interface Props {
  db: string;
  initialMode?: WriteMode;
  initialDoc?: JsonObject;
  doc_id?: string;
}

export default function WriteDocumentPanel({ db, initialMode = "insert", initialDoc, doc_id }: Props) {

  const allFields = useAllFields(db);

  const idField =
    allFields.isPending || allFields.isError
      ? undefined
      : Object.keys(allFields.data).find(
          (field) => allFields.data[field] === "id_auto",
        );

  const shouldAddId =
    !!doc_id &&
    !!idField &&
    !!initialDoc &&
    initialDoc[idField] !== doc_id;

  const documentWithId = shouldAddId
    ? { ...initialDoc, [idField]: doc_id }
    : initialDoc;

  const docIdAddedMessage = shouldAddId
    ? `Since auto_id is set, added id field ${idField} with value ${doc_id} to document.`
    : undefined;

  const [mode, setMode] = useState<WriteMode>(initialMode);
  const [text, setText] = useState(documentWithId ? pretty(documentWithId) : "");
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<unknown>(null);

  const insert = useInsertDocument(db);
  const upsert = useUpsertDocument(db);
  const replace = useReplaceDocument(db);
  const current = mode === "insert" ? insert : mode === "upsert" ? upsert : replace;

  const parsed = parseJsonObjects(text);
  const parseError = text.trim() && !parsed.ok ? parsed.error : undefined;

  const submit = async () => {
    if (!parsed.ok) return;
    setResult(null);
    setError(null);
    const m = mode === "insert" ? insert : mode === "upsert" ? upsert : replace;
    try {
      const response = await m.mutateAsync(parsed.value);
      setResult(response.title);
      if (response.data.failed) {
        const failures = response.data.results?.map((res) => ` id: ${res.id}(${res.message})`).join("");
        setError(failures ? `Failed documents:${failures}` : `Failed documents: ${response.data.failed}`);
      }
    } catch (err) {
      setError(getFailedDocumentsMessage(err) ?? err);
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
          message={docIdAddedMessage}
          value={text}
          onChange={(v) => {
            setText(v);
            setResult(null);
          }}
          error={parseError}
          rows={12}
          placeholder={PLACEHOLDER}
        />
        <ErrorMessage error={error} />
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
