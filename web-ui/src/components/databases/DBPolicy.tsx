import { useState } from "react";
import { useDatabasePolicy } from "../../hooks/useDatabases";
import type { Policy } from "../../types/database";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import SuccessMessage from "../ui/SuccessMessage";

interface Props {
  db_policy: Policy;
  db: string;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export default function DBPolicy({ db_policy, db }: Props) {
  const { save, isSaving, saveError } = useDatabasePolicy(db);
  const [policy, setPolicy] = useState(db_policy);
  const [justSaved, setJustSaved] = useState(false);
  const [fields, setFields]=useState(Object.keys(db_policy));
  const [newField, setNewField]=useState("");
  const [addFieldResult, setAddFieldResult]=useState<null | string>(null);
  const [addFieldError, setAddFieldError]=useState<null | string>(null);


  const [prevPolicy, setPrevPolicy] = useState(db_policy);

  if (db_policy !== prevPolicy) {
    setPrevPolicy(db_policy);
    if (same(policy, prevPolicy)) setPolicy(db_policy);
  }

  const dirty = !same(policy, db_policy);

  const update = (change: (draft: Policy) => void) => {
    setJustSaved(false);
    setPolicy((prev) => {
      const next = structuredClone(prev);
      change(next);
      return next;
    });
  };

  function addField(name: string) {
    const fieldName = name.trim();

    if (!fieldName) return;

    if (policy[fieldName]) {
      setAddFieldError(`Field ${fieldName} already exists`);
      return;
    }

    update((draft) => {
      draft[fieldName] = {
        $type: "none",
      };
    });

    setFields((previous) => [...previous, fieldName]);
    setNewField("");
    setAddFieldError(null);
    setAddFieldResult(`Added field ${fieldName}.`);
  }
    
  return(
    <form
        className="rounded-lg border border-gray-200 bg-white"
        onSubmit={(e) => {
        e.preventDefault();
        save(policy, { onSuccess: () => setJustSaved(true) });
        }}
    >
      <header className="flex flex-wrap items-center justify-between gap-3 border-b border-gray-200 px-4 py-3">
        <div>
            <h2 className="text-sm font-semibold text-gray-900">Database policy</h2>
            {dirty && <p className="text-xs text-amber-700">Unsaved changes</p>}
        </div>
        <div className="flex gap-2">
            {dirty && (
            <Button onClick={() => setPolicy(db_policy)} disabled={isSaving}>
              Discard
            </Button>
            )}
            <Button type="submit" variant="primary" disabled={!dirty} loading={isSaving}>
              Save
            </Button>
        </div>
      </header>
      <div className="space-y-6 p-4">
        <ErrorMessage error={saveError} prefix="Couldn't save policy" />
        {justSaved && !dirty && <SuccessMessage>Policy saved.</SuccessMessage>}
        <div className="flex-col space-y-6 p-4">
          {
            fields.map((field)=>{
              const pol=policy[field];
              return(
                <div key={field}>
                  <p className="text-xs font-semibold uppercase tracking-wide text-gray-500">{field}</p>
                  <p>{JSON.stringify(pol)}</p>
                </div>
              )
            })
          }
          <div className="flex flex-wrap items-center gap-3">
            <label htmlFor="add_field">Add field:</label>
            <input id="add_field" value={newField} onChange={(e) => {setNewField(e.target.value); setAddFieldError(null); setAddFieldResult(null);}} type="text" className="rounded-md border bg-white px-3 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500"></input>
            <Button  variant="primary" onClick={()=>addField(newField)}disabled={newField.trim() === ""} >+</Button>
            <ErrorMessage error={addFieldError} prefix="Field already exists" />
            {addFieldResult && <SuccessMessage>Field added.</SuccessMessage>}
          </div>
        </div>
      </div>
    </form>
  )
}

// export type FieldType = "none" | "text" | "integer" | "float" | "date" | "id" | "id_auto" | "struct" | "bool";
// export interface FieldPolicy {
//     $type: FieldType;
//     $searchable?: boolean;
//     $list?: boolean;
//     $weight?: { min: number; max: number };
//     $exact?: boolean;
//     $analyzer?: string;
//     $vector?: boolean;
// }