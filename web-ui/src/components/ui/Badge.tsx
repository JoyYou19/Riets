import type { ReactNode } from "react";

type Tone = "gray" | "green" | "blue" | "red" | "amber";

const tones: Record<Tone, string> = {
  gray: "text-fg-soft",
  green: "text-success-fg",
  blue: "text-accent-fg",
  red: "text-danger-fg",
  amber: "text-warning-fg",
};

export default function Badge({ tone = "gray", children }: { tone?: Tone; children: ReactNode }) {
  return (
    <span
      // className={`inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-xs font-medium ring-1 ring-inset ${tones[tone]}`}
      className={`inline-flex text-xs font-medium ${tones[tone]}`}
    >
      {children}
    </span>
  );
}
