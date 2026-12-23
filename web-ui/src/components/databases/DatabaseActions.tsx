import { useState } from "react";
import { useNavigate } from "react-router";
import type { DatabaseAction } from "../../api/databases";
import { useDatabaseAction } from "../../hooks/useDatabases";
import Button from "../ui/Button";
import ConfirmDialog from "../ui/ConfirmDialog";
import ErrorMessage from "../ui/ErrorMessage";

interface Props {
  name: string;
  running: boolean;
}

type Dangerous = "clear-database" | "delete-database";

/** Start/stop/restart/reindex buttons, plus clear and delete behind confirmation dialogs. */
export default function DatabaseActions({ name, running }: Props) {
  const navigate = useNavigate();
  const action = useDatabaseAction();
  const [confirming, setConfirming] = useState<Dangerous | null>(null);

  const isBusy = (a: DatabaseAction) => action.isPending && action.variables?.action === a;
  const run = (a: DatabaseAction) => action.mutate({ name, action: a });
  const openConfirm = (a: Dangerous) => {
    action.reset(); // clear an old error so it doesn't show up inside the dialog
    setConfirming(a);
  };

  return (
    <div className="flex flex-col items-end gap-2">
      <div className="flex flex-wrap justify-end gap-2">
        {running ? (
          <Button onClick={() => run("stop-database")} loading={isBusy("stop-database")} disabled={action.isPending}>
            Stop
          </Button>
        ) : (
          <Button
            variant="primary"
            onClick={() => run("start-database")}
            loading={isBusy("start-database")}
            disabled={action.isPending}
          >
            Start
          </Button>
        )}
        <Button onClick={() => run("restart-database")} loading={isBusy("restart-database")} disabled={action.isPending}>
          Restart
        </Button>
        <Button onClick={() => run("reindex")} loading={isBusy("reindex")} disabled={action.isPending}>
          Reindex
        </Button>
        <Button variant="ghost" className="text-danger-fg" onClick={() => openConfirm("clear-database")}>
          Clear
        </Button>
        <Button variant="danger" onClick={() => openConfirm("delete-database")}>
          Delete
        </Button>
      </div>

      {!confirming && action.isError && <ErrorMessage error={action.error} />}

      {confirming === "clear-database" && (
        <ConfirmDialog
          title="Clear database"
          message={
            <>
              This removes <strong>all documents</strong> from <span className="font-mono">{name}</span> but keeps
              the database. It can't be undone.
            </>
          }
          confirmLabel="Clear all documents"
          loading={action.isPending}
          error={action.error}
          onClose={() => setConfirming(null)}
          onConfirm={() =>
            action.mutate({ name, action: "clear-database" }, { onSuccess: () => setConfirming(null) })
          }
        />
      )}

      {confirming === "delete-database" && (
        <ConfirmDialog
          title="Delete database"
          message={
            <>
              This permanently deletes <span className="font-mono">{name}</span> and all its documents.
            </>
          }
          confirmLabel="Delete database"
          requireText={name}
          loading={action.isPending}
          error={action.error}
          onClose={() => setConfirming(null)}
          onConfirm={() =>
            action.mutate({ name, action: "delete-database" }, { onSuccess: () => navigate("/databases") })
          }
        />
      )}
    </div>
  );
}
