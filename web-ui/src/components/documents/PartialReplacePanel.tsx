import { useState } from "react";
import { usePartialReplace } from "../../hooks/useDocuments";
import { parseJsonObject } from "../../utils/json";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import Input from "../ui/Input";
import JsonTextarea from "../ui/JsonTextarea";
import Panel from "../ui/Panel";
import SuccessMessage from "../ui/SuccessMessage";
import type { PartialReplace } from "../../types/document";
import { ApiError } from "../../api/client";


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

export default function PartialReplacePanel({ db }: { db: string }) {

  const [partialReplaces, setPartialReplaces] = useState<PartialReplace[]>([{id:"",patch:{}}]);
  const [patchTexts, setPatchTexts] = useState<string[]>([""]);
  const [parseErrors, setParseErrors] = useState<(string | undefined)[]>([undefined]);

  const [result, setResult] = useState<string | null>(null);

  const patch = usePartialReplace(db);

  const submittable =
    partialReplaces.length > 0 &&
    partialReplaces.every((item) => item.id.trim().length > 0) &&
    patchTexts.length === partialReplaces.length &&
    patchTexts.every((text) => parseJsonObject(text).ok);

  return (
    <Panel title="Partial replace" description="Changes only the fields in the patch.">
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          if(!submittable)return;
          setResult(null);
          patch.mutate(
            partialReplaces,
            { onSuccess: (r) => setResult(`Patched ${r.data.partially_replaced} document(s).`) },
          );
        }}
      >
        {
          partialReplaces.map((_partial, i)=>{
            return partialReplaceForm(i)
          })
        }
        <Button onClick={() => {
          setPartialReplaces((current) => [...current, { id: "", patch: {} }]);
          setPatchTexts((current) => [...current, ""]);
          setParseErrors((current) => [...current, undefined]);
        }}>Add partial replace doc</Button>
        {patch.error && <ErrorMessage error={`${patch.error.message}. ${getFailedDocumentsMessage(patch.error)}`} />}
        {result && <SuccessMessage>{result}</SuccessMessage>}
        <div className="flex justify-end">
          <Button type="submit" variant="primary" disabled={!submittable} loading={patch.isPending}>
            Apply patches
          </Button>
        </div>
      </form>
    </Panel>
  );
  function partialReplaceForm(index:number){
    return(
      <div key={index} className="border rounded-lg border-line-strong p-2">
        <div>
          <Input 
            label="Document id"
            value={partialReplaces[index].id}
            onChange={(e) => {
              const value = e.currentTarget.value;
              setPartialReplaces((current) =>
                current.map((item, i) => (i === index ? { ...item, id: value } : item)),
              );
            }}
            placeholder="doc-1" 
          />
        </div>
        <JsonTextarea
          label="Patch (JSON)"
          value={patchTexts[index]}
          onChange={(text) => {
            setPatchTexts((current) =>
              current.map((currentText, i) => (i === index ? text : currentText)),
            );
            const parsed = parseJsonObject(text);

            setParseErrors((current) => {
              const next = [...current];
              next[index] = parsed.ok ? undefined : parsed.error;
              return next;
            });

            if (parsed.ok) {
              setPartialReplaces((current) =>
                current.map((item, i) =>
                  i === index ? { ...item, patch: parsed.value } : item,
                ),
              );
            }

            setResult(null);
          }}
          error={parseErrors[index]}
          rows={5}
          placeholder={'{ "year": 2026 }'}
        />
        <Button variant="danger" size="sm" className="shrink-0" onClick={() => {
          setPartialReplaces((current) => current.filter((_, i) => i !== index));
          setPatchTexts((current) => current.filter((_, i) => i !== index));
          setParseErrors((current) => current.filter((_, i) => i !== index));
        }}
        >Delete</Button>
      </div>
    )
  }
}