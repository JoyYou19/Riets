import { useState } from "react";
import { useDatabasePolicy } from "../../hooks/useDatabases";
import type { Policy } from "../../types/database";
import Button from "../ui/Button";

interface Props {
  db_policy: Policy;
  db: string;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export default function DBPolicy({ db_policy, db }: Props) {
      const { save, isSaving, saveError } = useDatabasePolicy(db);
      const [policy, setPolicy] = useState(db_policy);
      const [justSaved, setJustSaved] = useState(false);
    
      const [prevPolicy, setPrevPolicy] = useState(db_policy);

      if (policy !== prevPolicy) {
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
//     $repeated?: boolean;
//     $subfields?: Record<string, FieldPolicy>;
//     $full_path: string;
//     $analyzer?: string;
//     $row_keyed?: boolean;
//     $depth?: number;
//     $stemming?: string;
//     $vector?: boolean;
// }
// export type Policy = Record<string, FieldPolicy>;
// export type GetPolicyResponse = ApiResponse<Policy>;