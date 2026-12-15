import type { ReactNode } from "react";

export default function SuccessMessage({ children }: { children: ReactNode }) {
  return (
    <div role="status" className="flex flex-col gap-1 rounded-md border border-green-200 bg-green-50 px-3 py-2 text-sm text-green-800">
      {children}
    </div>
  );
}
