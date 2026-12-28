import type { ReactNode } from "react";

export default function SuccessMessage({ children }: { children: ReactNode }) {
  return (
    <div role="status" className="flex flex-col gap-1 rounded-md border border-success-line bg-success-soft px-3 py-2 text-sm text-success-fg">
      {children}
    </div>
  );
}
