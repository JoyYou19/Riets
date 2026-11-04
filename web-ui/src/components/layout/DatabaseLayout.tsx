import { Link, NavLink, Outlet, useParams } from "react-router";
import { useDatabaseList } from "../../hooks/useDatabases";
import DatabaseActions from "../databases/DatabaseActions";
import RunningBadge from "../databases/RunningBadge";

const tabClass = ({ isActive }: { isActive: boolean }) =>
  `-mb-px border-b-2 pb-3 text-sm ${
    isActive ? "border-blue-600 font-medium text-gray-900" : "border-transparent text-gray-500 hover:text-gray-800"
  }`;

/**
 * Shared frame for /databases/:name/* — title, actions and tabs.
 * The tab's page (Overview / Documents / Search) renders in <Outlet />.
 */
export default function DatabaseLayout() {
  const { name = "" } = useParams();
  const { data: databases } = useDatabaseList();
  const db = databases?.find((d) => d.name === name);

  if (databases && !db) {
    return (
      <div className="px-4 py-10 sm:px-8">
        <p className="text-gray-900">
          Database <span className="font-mono">{name}</span> doesn't exist.
        </p>
        <Link to="/databases" className="mt-2 inline-block text-sm text-blue-700 hover:underline">
          ← Back to databases
        </Link>
      </div>
    );
  }

  const base = `/databases/${encodeURIComponent(name)}`;

  return (
    <div>
      <header className="border-b border-gray-200 bg-white px-4 pt-6 sm:px-8">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div>
            <Link to="/databases" className="text-xs text-gray-500 hover:text-gray-800">
              ← Databases
            </Link>
            <h1 className="mt-1 flex items-center gap-3 text-2xl font-semibold tracking-tight">
              {name}
              {db && <RunningBadge running={db.running} />}
            </h1>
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
        </nav>
      </header>

      <div className="px-4 py-6 sm:px-8">
        {/* key={name}: switching databases gives the page fresh state (empty forms, no old results) */}
        <Outlet key={name} />
      </div>
    </div>
  );
}
