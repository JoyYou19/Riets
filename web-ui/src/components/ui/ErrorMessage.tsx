import { ApiError } from "../../api/client";

/** Shows any thrown error. For ApiError it also shows the request id, handy for server logs. */
export default function ErrorMessage({ error, prefix }: { error: unknown; prefix?: string }) {
  if (!error) return null;

  const message = error instanceof Error ? error.message : String(error);
  const title = error instanceof ApiError ? error.title : undefined;
  const requestId = error instanceof ApiError ? error.requestId : undefined;

  return (
    <div role="alert" className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700">
      {prefix && <span className="font-medium">{prefix}: </span>}
      {title && <h2 className="mt-1 font-mono text-md text-red-700">{title}</h2>}
      {message}
      {requestId && <div className="mt-1 font-mono text-xs text-red-500">request id: {requestId}</div>}
    </div>
  );
}
