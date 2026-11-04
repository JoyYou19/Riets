import Spinner from "./Spinner";

export default function Loading({ label = "Loading…" }: { label?: string }) {
  return (
    <div className="flex items-center gap-2 py-8 text-sm text-gray-500">
      <Spinner /> {label}
    </div>
  );
}
