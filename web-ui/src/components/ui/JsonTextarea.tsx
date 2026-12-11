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
        <label htmlFor={id} className="block text-sm font-medium text-gray-700">
          {label}
        </label>
        {message && <p className="text-xs font-mono text-gray-500">{message}</p>}
      </div>
      <textarea
        id={id}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        rows={rows}
        spellCheck={false}
        placeholder={placeholder}
        aria-invalid={!!error}
        className={`w-full rounded-md border bg-white px-3 py-2 font-mono text-xs leading-relaxed outline-none focus:ring-2 focus:ring-blue-500 ${
          error ? "border-red-400" : "border-gray-300"
        }`}
      />
      {error && <p className="text-xs text-red-600">{error}</p>}
    </div>
  );
}
