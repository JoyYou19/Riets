import { useState } from "react";
import EmptyState from "../ui/EmptyState";
import Input from "../ui/Input";
import type { FieldType } from "../../types/database";

const formatPolicy = (v: unknown) => (typeof v === "object" && v !== null ? JSON.stringify(v) : String(v));

export default function FieldsTable({ fields }: { fields: Record<string, FieldType> }) {
  const [filter, setFilter] = useState("");

  const all = Object.entries(fields).sort(([a], [b]) => a.localeCompare(b));
  const rows = all.filter(([field]) => field.toLowerCase().includes(filter.toLowerCase()));

  if (all.length === 0) {
    return <EmptyState title="No fields yet">Fields show up here once documents are inserted.</EmptyState>;
  }

  return (
    <div className="space-y-3">
      <div className="max-w-xs">
        <Input
          aria-label="Filter fields"
          placeholder={`Filter ${all.length} fields`}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
        />
      </div>
      <div className="table-box">
        <table className="data-table">
          <thead>
            <tr>
              <th>Field</th>
              <th>Index policy</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(([field, policy]) => (
              <tr key={field}>
                <td className="py-2 font-mono text-xs text-fg">{field}</td>
                <td className="py-2 font-mono text-xs text-fg-soft">{formatPolicy(policy)}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {rows.length === 0 && <p className="px-4 py-3 text-sm text-muted">No fields match "{filter}".</p>}
      </div>
    </div>
  );
}
