import { NavLink, Outlet } from "react-router";
import { useLogout } from "../../hooks/useAuthApi";
import { useDatabaseList } from "../../hooks/useDatabases";
import Button from "../ui/Button";
import ThemeToggle from "../ui/ThemeToggle";

const navClass = ({ isActive }: { isActive: boolean }) =>
  `block rounded-md px-3 py-1.5 text-sm ${
    isActive ? "bg-subtle font-medium text-fg" : "text-fg-soft hover:bg-hover hover:text-fg"
  }`;

const subNavClass = ({ isActive }: { isActive: boolean }) =>
  `flex items-center gap-2 rounded-md px-2 py-1 text-sm ${
    isActive ? "bg-accent-soft font-medium text-accent-fg" : "text-fg-soft hover:bg-hover hover:text-fg"
  }`;

/** Sidebar + main area. The matched child route renders in <Outlet />. */
export default function AppLayout() {
  const logout = useLogout();
  const { data: databases } = useDatabaseList(); // same cache entry as DatabasesPage → no extra request

  return (
    <div className="flex h-screen bg-canvas text-fg">
      <aside className="flex w-60 shrink-0 flex-col border-r border-line bg-surface">
        <div className="flex justify-between items-center pl-5 pr-3 py-4 text-sm font-semibold tracking-tight">Corelamo <ThemeToggle/></div>
        <nav className="flex-1 space-y-1 overflow-y-auto px-3" aria-label="Main">
          <NavLink to="/databases" end className={navClass}>
            Databases
          </NavLink>

          {databases && databases.length > 0 && (
            <ul className="ml-3 space-y-0.5 border-l border-line pl-2">
              {databases.map((db) => (
                <li key={db.name}>
                  <NavLink to={`/databases/${encodeURIComponent(db.name)}`} className={subNavClass}>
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

          <NavLink to="/users" className={navClass}>
            Users
          </NavLink>
          <NavLink to="/config" className={navClass}>
            Configuration
          </NavLink>
        </nav>

        <div className="border-t border-line p-3">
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
