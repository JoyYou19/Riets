import { Link } from "react-router";

export default function NotFoundPage() {
  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-2 bg-canvas px-4 text-center">
      <p className="text-sm font-medium text-muted">404</p>
      <h1 className="text-xl font-semibold text-fg">Page not found</h1>
      <Link to="/databases" className="text-sm text-accent-fg hover:underline">
        Go to databases
      </Link>
    </div>
  );
}
