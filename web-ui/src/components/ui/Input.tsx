import { useId, type InputHTMLAttributes } from "react";

interface Props extends InputHTMLAttributes<HTMLInputElement> {
  label?: string;
  hint?: string;
  error?: string;
}

export default function Input({ label, hint, error, id, className = "", ...rest }: Props) {
  const autoId = useId();
  const inputId = id ?? autoId;

  return (
    <div className="space-y-1">
      {label && (
        <label htmlFor={inputId} className="block text-sm font-medium text-fg-soft">
          {label}
        </label>
      )}
      <input
        id={inputId}
        aria-invalid={!!error}
        {...rest}
        className={`w-full rounded-md border bg-surface px-3 py-1.5 text-sm outline-none focus:ring-2 focus:ring-accent ${
          error ? "border-danger-line" : "border-line-strong"
        } ${className}`}
      />
      {error ? (
        <p className="text-xs text-danger-fg">{error}</p>
      ) : (
        hint && <p className="text-xs text-muted">{hint}</p>
      )}
    </div>
  );
}
