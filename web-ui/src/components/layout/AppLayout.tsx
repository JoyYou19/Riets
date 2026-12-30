import { NavLink, Outlet } from "react-router";
import { useLogout } from "../../hooks/useAuthApi";
import { useDatabaseList } from "../../hooks/useDatabases";
import Button from "../ui/Button";
import ThemeToggle from "../ui/ThemeToggle";

/** Sidebar + main area. The matched child route renders in <Outlet />. */
export default function AppLayout() {
  const logout = useLogout();
  const { data: databases } = useDatabaseList(); // same cache entry as DatabasesPage → no extra request

  return (
    <div className="app-shell">
      <aside className="app-sidebar">
        <div className="flex justify-between items-center pl-5 pr-3 py-4 text-sm font-semibold tracking-tight">Corelamo <ThemeToggle/></div>
        <nav className="flex-1 space-y-1 overflow-y-auto px-3" aria-label="Main">
          <NavLink to="/databases" end className="nav-link">
            Databases
          </NavLink>

          {databases && databases.length > 0 && (
            <ul className="ml-3 space-y-0.5 border-l border-line pl-2">
              {databases.map((db) => (
                <li key={db.name}>
                  <NavLink to={`/databases/${encodeURIComponent(db.name)}`} className="subnav-link">
                    <span
                      aria-hidden
                      className={`h-1.5 w-1.5 shrink-0 rounded-full ${db.running ? "bg-success-dot" : "bg-danger-fg"}`}
                    />
                    <span className="truncate">{db.name}</span>
                  </NavLink>
                </li>
              ))}
            </ul>
          )}

          <NavLink to="/users" className="nav-link">
            Users
          </NavLink>
          <NavLink to="/config" className="nav-link">
            Configuration
          </NavLink>
        </nav>

        <div className="border-t border-line p-3">
          <Button variant="ghost" className="w-full justify-start" onClick={logout}>
            Log out
          </Button>
        </div>
      </aside>

      <main className="app-main">
        <div className="app-content">
          <Outlet />
        </div>
      </main>
    </div>
  );
}
