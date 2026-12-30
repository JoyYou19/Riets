import type { ReactNode } from "react";

interface Props {
  label: string;
  value: ReactNode;
  hint?: ReactNode;
}

export default function StatCard({ label, value, hint }: Props) {
  return (
    <div className="panel px-4 py-3">
      <p className="text-xs font-medium uppercase tracking-wide text-muted">{label}</p>
      <p className="mt-1 text-2xl font-semibold tabular-nums text-fg">{value}</p>
      {hint && <p className="hint mt-0.5">{hint}</p>}
    </div>
  );
}
