import { Link } from "react-router";
import { useDatabaseAction } from "../../hooks/useDatabases";
import type { DatabaseSummary } from "../../types/database";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import RunningBadge from "./RunningBadge";

export default function DatabaseList({ databases }: { databases: DatabaseSummary[] }) {
  const action = useDatabaseAction();
  const busyName = action.isPending ? action.variables?.name : undefined;

  return (
    <div className="table-box">
      <table className="data-table">
        <thead>
          <tr>
            <th>Name</th>
            <th>Status</th>
            <th>
              <span className="sr-only">Actions</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {databases.map((db) => {
            const base = `/databases/${encodeURIComponent(db.name)}`;
            return (
              <tr key={db.name} className="hover:bg-hover">
                <td>
                  <Link to={base} className="font-medium text-accent-fg hover:underline">
                    {db.name}
                  </Link>
                </td>
                <td>
                  <RunningBadge running={db.running} />
                </td>
                <td>
                  <div className="flex items-center justify-end gap-3">
                    <Link to={`${base}/documents`} className="text-xs text-fg-soft hover:text-fg">
                      Documents
                    </Link>
                    <Link to={`${base}/search`} className="text-xs text-fg-soft hover:text-fg">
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
        <div className="border-t border-line p-3">
          <ErrorMessage error={action.error} prefix={action.variables?.name} />
        </div>
      )}
    </div>
  );
}
