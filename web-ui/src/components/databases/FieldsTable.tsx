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
      <div className="overflow-hidden rounded-lg border border-gray-200 bg-white">
        <table className="w-full text-sm">
          <thead className="bg-gray-50 text-left text-xs uppercase tracking-wide text-gray-500">
            <tr>
              <th className="px-4 py-2 font-medium">Field</th>
              <th className="px-4 py-2 font-medium">Index policy</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-gray-100">
            {rows.map(([field, policy]) => (
              <tr key={field}>
                <td className="px-4 py-2 font-mono text-xs text-gray-900">{field}</td>
                <td className="px-4 py-2 font-mono text-xs text-gray-600">{formatPolicy(policy)}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {rows.length === 0 && <p className="px-4 py-3 text-sm text-gray-500">No fields match "{filter}".</p>}
      </div>
    </div>
  );
}
