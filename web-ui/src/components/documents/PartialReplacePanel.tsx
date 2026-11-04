import { useState } from "react";
import { usePartialReplace } from "../../hooks/useDocuments";
import { parseJsonObject } from "../../utils/json";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import Input from "../ui/Input";
import JsonTextarea from "../ui/JsonTextarea";
import Panel from "../ui/Panel";
import SuccessMessage from "../ui/SuccessMessage";

/** Patch some fields of one document without sending the whole thing. */
export default function PartialReplacePanel({ db }: { db: string }) {
  const [id, setId] = useState("");
  const [text, setText] = useState("");
  const [result, setResult] = useState<string | null>(null);
  const patch = usePartialReplace(db);

  const parsed = parseJsonObject(text);
  const parseError = text.trim() && !parsed.ok ? parsed.error : undefined;
  const canSubmit = id.trim() !== "" && parsed.ok;

  return (
    <Panel title="Partial replace" description="Changes only the fields in the patch.">
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          if (!parsed.ok || !id.trim()) return;
          setResult(null);
          patch.mutate(
            { partial_replaces: [{ id: id.trim(), patch: parsed.value }] },
            { onSuccess: (r) => setResult(`Patched ${r.data.partially_replaced} document(s).`) },
          );
        }}
      >
        <Input label="Document id" value={id} onChange={(e) => setId(e.target.value)} placeholder="book-1" />
        <JsonTextarea
          label="Patch (JSON)"
          value={text}
          onChange={setText}
          error={parseError}
          rows={5}
          placeholder={'{ "year": 1981 }'}
        />
        <ErrorMessage error={patch.error} />
        {result && <SuccessMessage>{result}</SuccessMessage>}
        <div className="flex justify-end">
          <Button type="submit" variant="primary" disabled={!canSubmit} loading={patch.isPending}>
            Apply patch
          </Button>
        </div>
      </form>
    </Panel>
  );
}
