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

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export default function DBPolicy({ db_policy, db }: Props) {
  const { save, isSaving, saveError } = useDatabasePolicy(db);
  const [policy, setPolicy] = useState(db_policy);
  const [justSaved, setJustSaved] = useState(false);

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
            <Button onClick={() =>{ setPolicy(db_policy); setAddFieldResult(null); setAddFieldError(null); }} disabled={isSaving}>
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
        <section className="space-y-4">
          <div>
            <h2 className="text-sm font-semibold text-gray-900">Document fields</h2>
            <p className="mt-1 text-sm text-gray-500">Configure the type and search behavior for each field.</p>
          </div>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-3">
            {Object.entries(policy.document).map(([field, pol]) => (
              <div key={field} className="min-w-0 rounded-xl border border-gray-200 bg-white p-4 shadow-sm">
                <div className="mb-4 flex min-w-0 items-center justify-between gap-3 border-b border-gray-100 pb-3">
                  <p className="min-w-0 break-all text-sm font-semibold text-gray-900">{field}</p>
                  <Button variant="danger" size="sm" className="shrink-0" onClick={() => update((draft) => { delete draft.document[field]; })}>Delete</Button>
                </div>
                <div className="space-y-3">
                  <div className="flex items-center justify-between gap-3">
                    <label className={labelClass}>Type</label>
                    <select
                      className={`${inputClass} w-36`}
                      value={pol.$type}
                      onChange={(e) => {
                        const value = e.currentTarget.value as FieldType;
                        update((draft) => {
                          draft.document[field].$type = value;
                        });
                      }}
                    >
                      {FIELD_TYPES.map((type) => <option key={type} value={type}>{type}</option>)}
                    </select>
                  </div>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Searchable</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={pol.$searchable === undefined ? true : pol.$searchable} onChange={(e) => update((draft) => { draft.document[field].$searchable = e.target.checked; })} />
                  </label>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>List</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={pol.$list === undefined ? true : pol.$list} onChange={(e) => update((draft) => { draft.document[field].$list = e.target.checked; })} />
                  </label>
                  <div className="flex items-start justify-between gap-3">
                    <span className={labelClass}>Weight</span>
                    <div className="space-y-2">
                      <div className="flex items-center gap-2">
                        <label className="w-8 text-xs text-gray-500">Min</label>
                        <input className={`${inputClass} w-20`} type="number" min={0} max={pol.$weight === undefined ? 100 : pol.$weight.max} value={pol.$weight === undefined ? 0 : pol.$weight.min} onChange={(e) => update((draft) => { draft.document[field].$weight = { min: Number(e.target.value), max: pol.$weight === undefined ? 100 : pol.$weight.max }; })} />
                      </div>
                      <div className="flex items-center gap-2">
                        <label className="w-8 text-xs text-gray-500">Max</label>
                        <input className={`${inputClass} w-20`} type="number" min={pol.$weight === undefined ? 0 : pol.$weight.min} max={100} value={pol.$weight === undefined ? 100 : pol.$weight.max} onChange={(e) => update((draft) => { draft.document[field].$weight = { max: Number(e.target.value), min: pol.$weight === undefined ? 0 : pol.$weight.min }; })} />
                      </div>
                    </div>
                  </div>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Exact</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={pol.$exact === undefined ? false : pol.$exact} onChange={(e) => update((draft) => { draft.document[field].$exact = e.target.checked; })} />
                  </label>
                  <div className="flex items-center justify-between gap-3">
                    <label className={labelClass}>Analyzer</label>
                    <select
                      className={`${inputClass} w-36 max-w-full`}
                      value={pol.$analyzer === undefined ? "$default" : pol.$analyzer}
                      onChange={(e) => update((draft) => { draft.document[field].$analyzer = e.currentTarget.value; })}
                    >
                      {Object.entries(policy.analyzers).map(([analyzer]) => <option key={analyzer} value={analyzer}>{analyzer}</option>)}
                    </select>
                  </div>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Vector</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={pol.$vector === undefined ? false : pol.$vector} onChange={(e) => update((draft) => { draft.document[field].$vector = e.target.checked; })} />
                  </label>
                </div>
              </div>
            ))}
          </div>
          <div className="flex flex-wrap items-end gap-3 p-4">
            <div className="min-w-48 flex-1">
              <label htmlFor="add_field" className={`${labelClass} mb-1`}>Add field</label>
              <input id="add_field" value={newField} onChange={(e) => { setNewField(e.target.value); setAddFieldError(null); setAddFieldResult(null); }} type="text" className={`${inputClass} w-full`} />
            </div>
            <Button variant="primary" onClick={() => addField(newField)} disabled={newField.trim() === ""}>Add field</Button>
            <ErrorMessage error={addFieldError} prefix="Field already exists" />
            {addFieldResult && <SuccessMessage>Field added.</SuccessMessage>}
          </div>
        </section>
        <section className="space-y-4 border-t border-gray-200 pt-6">
          <div>
            <h2 className="text-sm font-semibold text-gray-900">Analyzers</h2>
            <p className="mt-1 text-sm text-gray-500">Available analyzer configurations for this database.</p>
          </div>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-3">
            {Object.entries(policy.analyzers).map(([name, analyzer]) => (
              <div key={name} className="min-w-0 rounded-xl border border-gray-200 bg-gray-50 p-4">
                <p className="mb-2 break-all text-sm font-semibold text-gray-900">{name}</p>
                <pre className="overflow-x-auto whitespace-pre-wrap wrap-break-word rounded-lg bg-white p-3 font-mono text-xs leading-relaxed text-gray-600">{JSON.stringify(analyzer, null, 2)}</pre>
              </div>
            ))}
          </div>
        </section>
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