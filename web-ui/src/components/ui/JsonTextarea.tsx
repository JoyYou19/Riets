import { useId } from "react";

interface Props {
  label: string;
  message?: string;
  value: string;
  onChange: (value: string) => void;
  error?: string;
  rows?: number;
  placeholder?: string;
}

/** A monospace textarea for JSON. The parent parses the text and passes any error back in. */
export default function JsonTextarea({ label, message, value, onChange, error, rows = 10, placeholder }: Props) {
  const id = useId();
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between">
        <label htmlFor={id} className="block text-sm font-medium text-fg-soft">
          {label}
        </label>
        {message && <p className="text-xs font-mono text-muted">{message}</p>}
      </div>
      <textarea
        id={id}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        rows={rows}
        spellCheck={false}
        placeholder={placeholder}
        aria-invalid={!!error}
        className={`w-full rounded-md border bg-surface px-3 py-2 font-mono text-xs leading-relaxed outline-none focus:ring-2 focus:ring-accent ${
          error ? "border-danger-line" : "border-line-strong"
        }`}
      />
      {error && <p className="text-xs text-danger-fg">{error}</p>}
    </div>
  );
}
