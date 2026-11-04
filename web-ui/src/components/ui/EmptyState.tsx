import type { ReactNode } from "react";

interface Props {
  title: string;
  children?: ReactNode;
  action?: ReactNode;
}

export default function EmptyState({ title, children, action }: Props) {
  return (
    <div className="rounded-lg border border-dashed border-gray-300 bg-white px-6 py-10 text-center">
      <p className="font-medium text-gray-900">{title}</p>
      {children && <p className="mt-1 text-sm text-gray-500">{children}</p>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}
