import type { ReactNode } from "react";

type Tone = "gray" | "green" | "blue" | "red" | "amber";

// const tones: Record<Tone, string> = {
//   gray: "bg-gray-50 text-gray-600 ring-gray-500/20",
//   green: "bg-green-50 text-green-700 ring-green-600/20",
//   blue: "bg-blue-50 text-blue-700 ring-blue-600/20",
//   red: "bg-red-50 text-red-700 ring-red-600/20",
//   amber: "bg-amber-50 text-amber-800 ring-amber-600/20",
// };
const tones: Record<Tone, string> = {
  gray: "text-gray-600",
  green: "text-green-700",
  blue: "text-blue-700",
  red: "text-red-700",
  amber: "text-amber-800",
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
