import { NavLink, Outlet } from "react-router";
import { useLogout } from "../../hooks/useAuthApi";
import { useDatabaseList } from "../../hooks/useDatabases";
import Button from "../ui/Button";

const navClass = ({ isActive }: { isActive: boolean }) =>
  `block rounded-md px-3 py-1.5 text-sm ${
    isActive ? "bg-gray-100 font-medium text-gray-900" : "text-gray-600 hover:bg-gray-50 hover:text-gray-900"
  }`;

const subNavClass = ({ isActive }: { isActive: boolean }) =>
  `flex items-center gap-2 rounded-md px-2 py-1 text-sm ${
    isActive ? "bg-blue-50 font-medium text-blue-700" : "text-gray-600 hover:bg-gray-50 hover:text-gray-900"
  }`;

/** Sidebar + main area. The matched child route renders in <Outlet />. */
export default function AppLayout() {
  const logout = useLogout();
  const { data: databases } = useDatabaseList(); // same cache entry as DatabasesPage → no extra request

  return (
    <div className="flex h-screen bg-gray-50 text-gray-900">
      <aside className="flex w-60 shrink-0 flex-col border-r border-gray-200 bg-white">
        <div className="px-5 py-4 text-sm font-semibold tracking-tight">Corelamo</div>

        <nav className="flex-1 space-y-1 overflow-y-auto px-3" aria-label="Main">
          <NavLink to="/databases" end className={navClass}>
            Databases
          </NavLink>

          {databases && databases.length > 0 && (
            <ul className="ml-3 space-y-0.5 border-l border-gray-200 pl-2">
              {databases.map((db) => (
                <li key={db.name}>
                  <NavLink to={`/databases/${encodeURIComponent(db.name)}`} className={subNavClass}>
                    <span
                      aria-hidden
                      className={`h-1.5 w-1.5 shrink-0 rounded-full ${db.running ? "bg-green-500" : "bg-gray-300"}`}
                    />
                    <span className="truncate">{db.name}</span>
                  </NavLink>
                </li>
              ))}
            </ul>
          )}

          <NavLink to="/users" className={navClass}>
            Users
          </NavLink>
          <NavLink to="/config" className={navClass}>
            Configuration
          </NavLink>
        </nav>

        <div className="border-t border-gray-200 p-3">
          <Button variant="ghost" className="w-full justify-start" onClick={logout}>
            Log out
          </Button>
        </div>
      </aside>

      <main className="min-w-0 flex-1 overflow-y-auto scrollbar-gutter-stable">
        <Outlet />
      </main>
    </div>
  );
}
