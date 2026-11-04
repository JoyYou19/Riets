import { ROLES, type Role } from "../../types/auth";

interface Props {
  value: Role[];
  onChange: (roles: Role[]) => void;
}

/** One toggle chip per role. The chips come from the ROLES array, so a new role shows up automatically. */
export default function RolePicker({ value, onChange }: Props) {
  const toggle = (role: Role) =>
    onChange(
      value.includes(role)
        ? value.filter((r) => r !== role)
        : ROLES.filter((r) => r === role || value.includes(r)), // keeps ROLES order
    );

  return (
    <fieldset>
      <legend className="mb-1 block text-sm font-medium text-gray-700">Roles</legend>
      <div className="flex flex-wrap gap-2">
        {ROLES.map((role) => {
          const on = value.includes(role);
          return (
            <label
              key={role}
              className={`cursor-pointer select-none rounded-full border px-3 py-1 text-xs font-medium has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-blue-500 ${
                on ? "border-blue-600 bg-blue-50 text-blue-700" : "border-gray-300 text-gray-600 hover:bg-gray-50"
              }`}
            >
              <input type="checkbox" className="sr-only" checked={on} onChange={() => toggle(role)} />
              {role}
            </label>
          );
        })}
      </div>
    </fieldset>
  );
}
