import { useState } from "react";
import PageHeader from "../components/layout/PageHeader";
import Button from "../components/ui/Button";
import ConfirmDialog from "../components/ui/ConfirmDialog";
import EmptyState from "../components/ui/EmptyState";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import ChangePasswordDialog from "../components/users/ChangePasswordDialog";
import CreateUserDialog from "../components/users/CreateUserDialog";
import EditRolesDialog from "../components/users/EditRolesDialog";
import UserTable from "../components/users/UserTable";
import { useDeleteUser, useUsers } from "../hooks/useUsers";
import type { User } from "../types/auth";

// Which dialog is open. A union like this makes impossible states impossible:
// you can't have "roles" open without a user, or two dialogs at once.
type Dialog =
  | { type: "create" }
  | { type: "roles"; user: User }
  | { type: "password"; user: User }
  | { type: "delete"; user: User }
  | null;

export default function UsersPage() {
  const users = useUsers();
  const deleteUser = useDeleteUser();
  const [dialog, setDialog] = useState<Dialog>(null);
  const close = () => setDialog(null);

  return (
    <div className="px-4 py-6 sm:px-8">
      <PageHeader
        title="Users"
        description="Manage who can access the server and what they can do."
        actions={
          <Button variant="primary" onClick={() => setDialog({ type: "create" })}>
            New user
          </Button>
        }
      />

      {users.isPending ? (
        <Loading />
      ) : users.isError ? (
        <ErrorMessage error={users.error} prefix="Couldn't load users" />
      ) : users.data.length === 0 ? (
        <EmptyState title="No users" />
      ) : (
        <UserTable
          users={users.data}
          onEditRoles={(user) => setDialog({ type: "roles", user })}
          onChangePassword={(user) => setDialog({ type: "password", user })}
          onDelete={(user) => {
            deleteUser.reset();
            setDialog({ type: "delete", user });
          }}
        />
      )}

      {dialog?.type === "create" && <CreateUserDialog onClose={close} />}
      {dialog?.type === "roles" && <EditRolesDialog user={dialog.user} onClose={close} />}
      {dialog?.type === "password" && <ChangePasswordDialog username={dialog.user.username} onClose={close} />}
      {dialog?.type === "delete" && (
        <ConfirmDialog
          title="Delete user"
          message={
            <>
              Delete <span className="font-mono">{dialog.user.username}</span>? They'll lose access immediately.
            </>
          }
          confirmLabel="Delete user"
          loading={deleteUser.isPending}
          error={deleteUser.error}
          onClose={close}
          onConfirm={() => deleteUser.mutate(dialog.user.username, { onSuccess: close })}
        />
      )}
    </div>
  );
}
