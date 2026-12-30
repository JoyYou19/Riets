import type { User } from "../../types/auth";
import Badge from "../ui/Badge";
import Button from "../ui/Button";

interface Props {
  users: User[];
  onEditRoles: (user: User) => void;
  onChangePassword: (user: User) => void;
  onDelete: (user: User) => void;
}

/** Presentational: shows users and reports clicks upward. The page decides what each click opens. */
export default function UserTable({ users, onEditRoles, onChangePassword, onDelete }: Props) {
  return (
    <div className="table-box">
      <table className="data-table">
        <thead>
          <tr>
            <th>Username</th>
            <th>Roles</th>
            <th>
              <span className="sr-only">Actions</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {users.map((user) => (
            <tr key={user.username} className="hover:bg-hover">
              <td className="font-medium text-fg">{user.username}</td>
              <td>
                <div className="flex flex-wrap gap-1">
                  {user.roles.length === 0 ? (
                    <span className="text-xs text-faint">no roles</span>
                  ) : (
                    user.roles.map((r) => (
                      <Badge key={r} tone={r === "admin" ? "amber" : "gray"}>
                        {r}
                      </Badge>
                    ))
                  )}
                </div>
              </td>
              <td>
                <div className="flex justify-end gap-1">
                  <Button size="sm" variant="ghost" onClick={() => onEditRoles(user)}>
                    Roles
                  </Button>
                  <Button size="sm" variant="ghost" onClick={() => onChangePassword(user)}>
                    Password
                  </Button>
                  <Button size="sm" variant="ghost" className="text-danger-fg" onClick={() => onDelete(user)}>
                    Delete
                  </Button>
                </div>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
