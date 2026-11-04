import { Link } from "react-router";

export default function NotFoundPage() {
  return (
    <div className="flex min-h-screen flex-col items-center justify-center gap-2 bg-gray-50 px-4 text-center">
      <p className="text-sm font-medium text-gray-500">404</p>
      <h1 className="text-xl font-semibold text-gray-900">Page not found</h1>
      <Link to="/databases" className="text-sm text-blue-700 hover:underline">
        Go to databases
      </Link>
    </div>
  );
}
