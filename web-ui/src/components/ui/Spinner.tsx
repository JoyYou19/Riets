export default function Spinner({ size = "md" }: { size?: "sm" | "md" }) {
  const dims = size === "sm" ? "h-3.5 w-3.5" : "h-5 w-5";
  return (
    <span
      role="status"
      aria-label="Loading"
      className={`inline-block shrink-0 animate-spin rounded-full border-2 border-current border-t-transparent ${dims}`}
    />
  );
}
