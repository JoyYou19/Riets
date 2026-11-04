import { useState } from "react";
import { useUpdateRoles } from "../../hooks/useUsers";
import type { User } from "../../types/auth";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import Modal from "../ui/Modal";
import RolePicker from "./RolePicker";

export default function EditRolesDialog({ user, onClose }: { user: User; onClose: () => void }) {
  const [roles, setRoles] = useState(user.roles); // start from the user's current roles
  const update = useUpdateRoles();

  const unchanged = roles.length === user.roles.length && roles.every((r) => user.roles.includes(r));

  return (
    <Modal title={`Roles for ${user.username}`} onClose={onClose}>
      <form
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          update.mutate({ username: user.username, roles }, { onSuccess: onClose });
        }}
      >
        <RolePicker value={roles} onChange={setRoles} />
        <ErrorMessage error={update.error} />
        <div className="flex justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" variant="primary" disabled={unchanged} loading={update.isPending}>
            Save roles
          </Button>
        </div>
      </form>
    </Modal>
  );
}
