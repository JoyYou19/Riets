import { useId, useRef, useState } from "react";
import Button from "../ui/Button";
import Panel from "../ui/Panel";
import { useInsertDocument, useReplaceDocument, useUpsertDocument } from "../../hooks/useDocuments";
import SegmentedControl from "../ui/SegmentedControl";
import SuccessMessage from "../ui/SuccessMessage";
import ErrorMessage from "../ui/ErrorMessage";
import { parseJsonObjects, type JsonObject } from "../../utils/json";
import type { WriteMode } from "./WriteDocumentPanel";

const MODES = [
  { value: "insert", label: "Insert" },
  { value: "upsert", label: "Upsert" },
  { value: "replace", label: "Replace" },
] as const;

const HELP: Record<WriteMode, string> = {
  insert: "Adds new documents. Fails if an id already exists.",
  upsert: "Inserts documents, or replaces them if the id already exists.",
  replace: "Replaces existing documents with the same id.",
};

interface Props {
  db: string;
  initialMode?: WriteMode;
}

export default function UploadDocumentPanel({ db, initialMode = "insert" }: Props) {
  const [mode, setMode] = useState<WriteMode>(initialMode);
  const [files, setFiles] = useState<File[]>([]);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const inputId = useId();
  const inputRef = useRef<HTMLInputElement>(null);

  const insert = useInsertDocument(db);
  const upsert = useUpsertDocument(db);
  const replace = useReplaceDocument(db);

  const clearFiles = () => {
    setFiles([]);
    if (inputRef.current) inputRef.current.value = "";
  };

  const submit = async () => {
    setResult(null);
    setError(null);

    const parsedFiles: { name: string; docs: JsonObject[] }[] = [];
    for (const file of files) {
      let text: string;
      try {
        text = await file.text();
      } catch {
        setError(`Couldn't read ${file.name}.`);
        return;
      }
      const parsed = parseJsonObjects(text);
      if (!parsed.ok) {
        setError(`${file.name}: ${parsed.error}`);
        return;
      }
      parsedFiles.push({ name: file.name, docs: parsed.value });
    }

    setBusy(true);
    let total = 0;
    let failed =0;
    let filesDone = 0;
    let response;
    try {
      for (const { name, docs } of parsedFiles) {
        try {
          switch (mode) {
            case "insert":
              response =await insert.mutateAsync(docs);
              total+=response.data.inserted;
              failed+=response.data.failed ?? 0;
              break;
            case "upsert":
              response =await upsert.mutateAsync(docs);
              total+=response.data.upserted;
              failed+=response.data.failed ?? 0;
              break;
            case "replace":
              response =await replace.mutateAsync(docs);
              total+=response.data.replaced;
              failed+=response.data.failed ?? 0;
              break;
          }
          filesDone++;
        } catch (err) {
          setError(err);
          setResult(
            filesDone > 0
              ? `Stopped at ${name}. ${filesDone} file(s) written, ${total} document(s) written, ${failed} documents failed.`
              : null,
          );
          return;
        }
      }
      setResult(`Wrote ${total} document(s), ${failed} documents failed, from ${filesDone} file(s).`);
      setError(
            failed > 0
              ? `Failed documents:${response?.data.results?.map((res)=>" id: "+res.id+ "("+res.message+")")}`
              : null,
          );
      clearFiles();
    } finally {
      setBusy(false);
    }
  };

  return (
    <Panel
      title="Upload documents"
      description={HELP[mode]}
      actions={
        <SegmentedControl
          label="Write mode"
          value={mode}
          options={MODES}
          onChange={(m) => {
            setMode(m);
            setResult(null);
            setError(null);
          }}
        />
      }
    >
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          if (!busy) submit();
        }}
      >
        {/* sr-only instead of hidden: invisible, but still reachable with Tab */}
        <input
          ref={inputRef}
          id={inputId}
          type="file"
          accept=".json,application/json"
          multiple
          className="peer sr-only"
          disabled={busy}
          onChange={(event) => {
            setFiles(Array.from(event.target.files ?? []));
            setResult(null);
            setError(null);
          }}
        />
        <label
          htmlFor={inputId}
          className="block cursor-pointer rounded-md border border-gray-300 bg-white px-3 py-1.5 text-sm text-gray-500 hover:bg-gray-50 peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500"
        >
          {files.length === 0
            ? "Select JSON files"
            : files.map((file, i) => (
                <div className="flex items-center gap-2" key={`${file.name}-${i}`}>
                  <span className="truncate font-mono text-xs text-gray-800">{file.name}</span>
                </div>
              ))}
        </label>
        <p className="text-xs text-gray-500">
          Select one or more JSON files to upload. Each file should contain a valid JSON object or an array of objects,
          where each object is a document that contains the id field specified in the database policy, unless AutoID is
          set.
        </p>
        {result && <SuccessMessage>{result}</SuccessMessage>}
        <ErrorMessage error={error} />
        <div className="flex justify-end gap-2">
          {files.length > 0 && !busy && <Button onClick={clearFiles}>Clear</Button>}
          <Button type="submit" variant="primary" disabled={files.length === 0} loading={busy}>
            {MODES.find((m) => m.value === mode)?.label}
          </Button>
        </div>
      </form>
    </Panel>
  );
}