import { Link } from "react-router";
import { useDatabaseAction } from "../../hooks/useDatabases";
import type { DatabaseSummary } from "../../types/database";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import RunningBadge from "./RunningBadge";

export default function DatabaseList({ databases }: { databases: DatabaseSummary[] }) {
  // One mutation for the whole table; `variables` tells us which row it's working on.
  const action = useDatabaseAction();
  const busyName = action.isPending ? action.variables?.name : undefined;

  return (
    <div className="overflow-hidden rounded-lg border border-gray-200 bg-white">
      <table className="w-full text-sm">
        <thead className="bg-gray-50 text-left text-xs uppercase tracking-wide text-gray-500">
          <tr>
            <th className="px-4 py-2 font-medium">Name</th>
            <th className="px-4 py-2 font-medium">Status</th>
            <th className="px-4 py-2">
              <span className="sr-only">Actions</span>
            </th>
          </tr>
        </thead>
        <tbody className="divide-y divide-gray-100">
          {databases.map((db) => {
            const base = `/databases/${encodeURIComponent(db.name)}`;
            return (
              <tr key={db.name} className="hover:bg-gray-50">
                <td className="px-4 py-2.5">
                  <Link to={base} className="font-medium text-blue-700 hover:underline">
                    {db.name}
                  </Link>
                </td>
                <td className="px-4 py-2.5">
                  <RunningBadge running={db.running} />
                </td>
                <td className="px-4 py-2.5">
                  <div className="flex items-center justify-end gap-3">
                    <Link to={`${base}/documents`} className="text-xs text-gray-600 hover:text-gray-900">
                      Documents
                    </Link>
                    <Link to={`${base}/search`} className="text-xs text-gray-600 hover:text-gray-900">
                      Search
                    </Link>
                    <Button
                      size="sm"
                      className="w-16"
                      loading={busyName === db.name}
                      disabled={action.isPending}
                      onClick={() =>
                        action.mutate({ name: db.name, action: db.running ? "stop-database" : "start-database" })
                      }
                    >
                      {db.running ? "Stop" : "Start"}
                    </Button>
                  </div>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {action.isError && (
        <div className="border-t border-gray-200 p-3">
          <ErrorMessage error={action.error} prefix={action.variables?.name} />
        </div>
      )}
    </div>
  );
}
