import { Link, NavLink, Outlet, useNavigate, useParams } from "react-router";
import { useDatabaseList, useRenameDatabase } from "../../hooks/useDatabases";
import DatabaseActions from "../databases/DatabaseActions";
import RunningBadge from "../databases/RunningBadge";
import { useState } from "react";
import Modal from "../ui/Modal";
import Input from "../ui/Input";
import ErrorMessage from "../ui/ErrorMessage";
import Button from "../ui/Button";

const tabClass = ({ isActive }: { isActive: boolean }) =>
  `-mb-px border-b-2 pb-3 text-sm ${
    isActive ? "border-blue-600 font-medium text-gray-900" : "border-transparent text-gray-500 hover:text-gray-800"
  }`;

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
      <div className="px-4 py-10 sm:px-8">
        <p className="text-gray-900">
          Database <span className="font-mono">{name}</span> doesn't exist.
        </p>
        <Link to="/databases" className="mt-2 inline-block text-sm text-blue-700 hover:underline">
          Back to databases
        </Link>
      </div>
    );
  }

  const base = `/databases/${encodeURIComponent(name)}`;

  return (
    <div>
      <header className="border-b border-gray-200 bg-white px-4 pt-6 sm:px-8">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div>
            <Link to="/databases" className="text-xs text-gray-500 hover:text-gray-800">
              Databases
            </Link>
            <div className="mt-1 flex flex-col gap-3">
              <h1 onClick={() => setRenaming(true)} className="text-2xl font-semibold tracking-tight cursor-pointer text-gray-900 hover:text-gray-600">
                {name}
              </h1>
              {db && <RunningBadge running={db.running} />}
            </div>
          </div>
          {db && <DatabaseActions name={name} running={db.running} />}
        </div>

        <nav className="mt-5 flex gap-6" aria-label="Database sections">
          <NavLink to={base} end className={tabClass}>
            Overview
          </NavLink>
          <NavLink to={`${base}/db_config`} className={tabClass}>
            Configuration
          </NavLink>
          <NavLink to={`${base}/policy`} className={tabClass}>
            Policy
          </NavLink>
          <NavLink to={`${base}/documents`} className={tabClass}>
            Documents
          </NavLink>
          <NavLink to={`${base}/search`} className={tabClass}>
            Search
          </NavLink>
          <NavLink to={`${base}/backups`} className={tabClass}>
            Backups
          </NavLink>
          <NavLink to={`${base}/logs`} className={tabClass}>
            Logs
          </NavLink>
          <NavLink to={`${base}/dictionary`} className={tabClass}>
            Dictionary
          </NavLink>
        </nav>
      </header>

      <div className="px-4 py-6 sm:px-8">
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
            <div className="flex justify-end gap-2">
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
