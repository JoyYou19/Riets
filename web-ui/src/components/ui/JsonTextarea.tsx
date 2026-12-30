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
        <label htmlFor={id} className="field-label">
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
        className={`control control-lg w-full py-2 font-mono text-xs leading-relaxed ${error ? "control-error" : ""}`}
      />
      {error && <p className="error-text">{error}</p>}
    </div>
  );
}
