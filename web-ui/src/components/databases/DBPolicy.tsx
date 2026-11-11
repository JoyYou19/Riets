import { useState } from "react";
import { useDatabasePolicy } from "../../hooks/useDatabases";
import type { Policy, FieldType } from "../../types/database";
import { FIELD_TYPES } from "../../types/database";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import SuccessMessage from "../ui/SuccessMessage";

interface Props {
  db_policy: Policy;
  db: string;
}
const POLICIES= ["searchable","list","weight","exact", "analyzer", "vector"];

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export default function DBPolicy({ db_policy, db }: Props) {
  const { save, isSaving, saveError } = useDatabasePolicy(db);
  const [policy, setPolicy] = useState(db_policy);
  const [justSaved, setJustSaved] = useState(false);

  const [newField, setNewField]=useState("");
  const [addFieldResult, setAddFieldResult]=useState<null | string>(null);
  const [addFieldError, setAddFieldError]=useState<null | string>(null);

  const [newPolicy, setNewPolicy]=useState<Record<string, string>>({});
  const [addPolicyResult, setAddPolicyResult]=useState<null | string>(null);
  const [addPolicyError, setAddPolicyError]=useState<null | string>(null);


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
    if (policy.document[fieldName]) {
      setAddFieldError(`Field ${fieldName} already exists`);
      return;
    }
    update((draft) => {
      draft.document[fieldName] = {
        $type: "none",
      };
    });
    setNewField("");
    setAddFieldError(null);
    setAddFieldResult(`Added field ${fieldName}.`);
  }

  function addPolicy(field: string, pol:string) {
    const fieldName = field.trim();
    if (!fieldName) return;
    if (!pol) return;
    switch (pol){
      case "searchable":
        if (policy.document[fieldName].$searchable) {
          setAddPolicyError(`Policy searchable for field ${fieldName} already exists`);
          return;
        }
        update((draft) => {
          draft.document[fieldName].$searchable = true;
        });
        break;
      case "list":
        if (policy.document[fieldName].$list) {
          setAddPolicyError(`Policy list for field ${fieldName} already exists`);
          return;
        }
        update((draft) => {
          draft.document[fieldName].$list = true;
        });
        break;
      case "weight":
        if (policy.document[fieldName].$weight) {
          setAddPolicyError(`Policy weight for field ${fieldName} already exists`);
          return;
        }
        update((draft) => {
          draft.document[fieldName].$weight = {min:0, max:100};
        });
        break;
      case "exact":
        if (policy.document[fieldName].$exact) {
          setAddPolicyError(`Policy exact for field ${fieldName} already exists`);
          return;
        }
        update((draft) => {
          draft.document[fieldName].$exact = false;
        });
        break;
      case "analyzer":
        if (policy.document[fieldName].$analyzer) {
          setAddPolicyError(`Policy analyzer for field ${fieldName} already exists`);
          return;
        }
        update((draft) => {
          draft.document[fieldName].$analyzer = "$default";
        });
        break;
      case "vector":
        if (policy.document[fieldName].$vector) {
          setAddPolicyError(`Policy vector for field ${fieldName} already exists`);
          return;
        }
        update((draft) => {
          draft.document[fieldName].$vector = false;
        });
        break;
    }
    setNewPolicy((previous)=>({
      ...previous,
      [fieldName]: "",
    }));
    setAddPolicyError(null);
    setAddPolicyResult(`Added policy ${pol} to field ${fieldName}.`);
  }


  const inputClass ="rounded-md border border-gray-300 bg-white px-2 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500 invalid:border-red-400";
  const labelClass="block text-sm text-gray-700";

    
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
            <Button onClick={() =>{ setPolicy(db_policy); setAddFieldResult(null); setAddFieldError(null); setAddPolicyResult(null); setAddPolicyError(null)}} disabled={isSaving}>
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
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide">Document:</h2>
        <div className="px-2 space-y-2 ">
          {
            Object.entries(policy.document).map(([field, pol])=>{
              const selectedPolicy = newPolicy[field] ?? "";
              return(
                <div key={field} className="border-b border-gray-200 px-4 py-3 ">
                  <p className="text-xs font-semibold uppercase tracking-wide text-gray-500">{field}</p>
                  <div className="flex-col space-y-6 px-4">
                    <div className="flex gap-2 items-center">
                      <label className={labelClass}>Type:</label>
                      <select
                        className={`${inputClass} w-40`}
                        value={pol.$type}
                        onChange={(e) => {
                          const value = e.currentTarget.value as FieldType;
                          update((draft) => {
                            draft.document[field].$type = value;
                          });
                        }}
                      >
                        {FIELD_TYPES.map((type) => (
                          <option key={type} value={type}>
                            {type}
                          </option>
                        ))}
                      </select>
                    </div>
                    {
                      pol.$searchable !== undefined &&(
                        <div className="flex gap-2 items-center">
                          <label className={labelClass}>Searchable:</label>
                          <input className={inputClass} type="checkbox" checked={pol.$searchable} onChange={(e)=>{update((draft)=>{draft.document[field].$searchable=e.target.checked})}}/>
                        </div>
                      )
                    }
                    {
                      pol.$list &&(
                        <div className="flex gap-2 items-center">
                          <label className={labelClass}>List:</label>
                        </div>
                      )
                    }
                    {
                      pol.$weight &&(
                        <div className="flex gap-2 items-center">
                          <label className={labelClass}>Weight:</label>
                        </div>
                      )
                    }
                    {
                      pol.$exact &&(
                        <div className="flex gap-2 items-center">
                          <label className={labelClass}>Exact:</label>

                        </div>
                      )
                    }
                    {
                      pol.$analyzer &&(
                        <div className="flex gap-2 items-center">
                          <label className={labelClass}>Analyzer:</label>
                        </div>
                      )
                    }
                    {
                      pol.$vector &&(
                        <div className="flex gap-2 items-center">
                          <label className={labelClass}>Vector:</label>
                        </div>
                      )
                    }
                  </div>
                  <div className="flex flex-wrap items-center gap-3  px-4 py-3">
                    <label htmlFor={`add_${field}_policy`} className={labelClass}>Add field policy:</label>
                    <select
                        id={`add_${field}_policy`}
                        className={`${inputClass} w-40`}
                        value={selectedPolicy}
                        onChange={(e) => {
                          const value = e.currentTarget.value;
                          setNewPolicy((previous) => ({ ...previous, [field]: value }));
                          setAddPolicyError(null);
                          setAddPolicyResult(null);
                        }}
                      >
                        <option value="" disabled>Select a policy...</option>
                        {POLICIES.map((type) => (
                          <option key={type} value={type}>
                            {type}
                          </option>
                        ))}
                    </select>
                    <Button variant="primary" onClick={() => addPolicy(field, selectedPolicy)} disabled={!selectedPolicy}>+</Button>
                    <ErrorMessage error={addPolicyError} prefix="Policy already exists" />
                    {addPolicyResult && <SuccessMessage>Policy added.</SuccessMessage>}
                  </div>
                </div>
              )
            })
          }
          <div className="flex flex-wrap items-center gap-3  px-4 py-3">
            <label htmlFor="add_field" className={labelClass}>Add field:</label>
            <input id="add_field" value={newField} onChange={(e) => {setNewField(e.target.value); setAddFieldError(null); setAddFieldResult(null);}} type="text" className={inputClass}></input>
            <Button  variant="primary" onClick={()=>addField(newField)}disabled={newField.trim() === ""} >+</Button>
            <ErrorMessage error={addFieldError} prefix="Field already exists" />
            {addFieldResult && <SuccessMessage>Field added.</SuccessMessage>}
          </div>
        </div>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide">Analyzers:</h2>
        <div className="px-2 space-y-2">
          ...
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