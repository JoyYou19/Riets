import { Link, NavLink, Outlet, useNavigate, useParams } from "react-router";
import { useDatabaseList, useRenameDatabase } from "../../hooks/useDatabases";
import DatabaseActions from "../databases/DatabaseActions";
import RunningBadge from "../databases/RunningBadge";
import { useState } from "react";
import Modal from "../ui/Modal";
import Input from "../ui/Input";
import ErrorMessage from "../ui/ErrorMessage";
import Button from "../ui/Button";

export default function DatabaseLayout() {
  const { name = "" } = useParams();
  const navigate = useNavigate();
  const { data: databases } = useDatabaseList();
  const db = databases?.find((d) => d.name === name);
  const renameDatabase = useRenameDatabase();
  const [renaming, setRenaming] = useState(false);
  const [typed, setTyped] = useState("");


  if (databases && !db) {
    return (
      <div className="px-8 py-10">
        <p className="text-fg">
          Database <span className="font-mono">{name}</span> doesn't exist.
        </p>
        <Link to="/databases" className="mt-2 inline-block text-sm text-accent-fg hover:underline">
          Back to databases
        </Link>
      </div>
    );
  }

  const base = `/databases/${encodeURIComponent(name)}`;

  return (
    <div>
      <header className="border-b border-line bg-surface px-8 pt-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div>
            <Link to="/databases" className="text-xs text-muted hover:text-fg">
              Databases
            </Link>
            <div className="mt-1 flex flex-col gap-3">
              <h1 onClick={() => setRenaming(true)} className="page-title cursor-pointer hover:text-fg-soft">
                {name}
              </h1>
              {db && <RunningBadge running={db.running} />}
            </div>
          </div>
          {db && <DatabaseActions name={name} running={db.running} />}
        </div>

        <nav className="mt-5 flex gap-6" aria-label="Database sections">
          <NavLink to={base} end className="tab">
            Overview
          </NavLink>
          <NavLink to={`${base}/db_config`} className="tab">
            Configuration
          </NavLink>
          <NavLink to={`${base}/policy`} className="tab">
            Policy
          </NavLink>
          <NavLink to={`${base}/documents`} className="tab">
            Documents
          </NavLink>
          <NavLink to={`${base}/search`} className="tab">
            Search
          </NavLink>
          <NavLink to={`${base}/backups`} className="tab">
            Backups
          </NavLink>
          <NavLink to={`${base}/logs`} className="tab">
            Logs
          </NavLink>
          <NavLink to={`${base}/dictionary`} className="tab">
            Dictionary
          </NavLink>
        </nav>
      </header>

      <div className="page">
        <Outlet key={name} />
      </div>
      {renaming && (db?.running ?(
        <Modal title="Rename Database" onClose={() => setRenaming(false)}>
          To rename a database, it must be stopped first.
        </Modal>
      ):(
        <Modal title="Rename Database" onClose={() => setRenaming(false)}>
          <form
            className="space-y-4"
            onSubmit={(e) => {
              e.preventDefault();
              renameDatabase.mutate(
                { name, new_name: typed },
                {
                  onSuccess: (_res, { new_name }) => {
                    setRenaming(false);
                    navigate(`/databases/${encodeURIComponent(new_name)}`, { replace: true });
                  },
                },
              );
            }}
          >
            <Input
              label="New database name"
              onChange={(e) => setTyped(e.target.value)}
              autoFocus
            />
            <ErrorMessage error={renameDatabase.error} />
            <div className="form-actions">
              <Button onClick={() => setRenaming(false)}>Cancel</Button>
              <Button type="submit" variant="danger" disabled={typed==""} loading={renameDatabase.isPending}>
                Rename
              </Button>
            </div>
          </form>
        </Modal>
      ))}
    </div>
  );
}
