import { useState } from "react";
import { useCreateUser } from "../../hooks/useUsers";
import type { Role } from "../../types/auth";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import Input from "../ui/Input";
import Modal from "../ui/Modal";
import RolePicker from "./RolePicker";

export default function CreateUserDialog({ onClose }: { onClose: () => void }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [roles, setRoles] = useState<Role[]>(["viewer"]);
  const create = useCreateUser();

  const mismatch = confirm !== "" && confirm !== password;
  const canSubmit = username.trim() !== "" && password !== "" && password === confirm;

  return (
    <Modal title="New user" onClose={onClose}>
      <form
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (!canSubmit) return;
          create.mutate({ username: username.trim(), password, roles }, { onSuccess: onClose });
        }}
      >
        <Input
          label="Username"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          autoComplete="off"
          autoFocus
        />
        <Input
          label="Password"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="new-password"
        />
        <Input
          label="Confirm password"
          type="password"
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
          autoComplete="new-password"
          error={mismatch ? "Passwords don't match" : undefined}
        />
        <RolePicker value={roles} onChange={setRoles} />
        <ErrorMessage error={create.error} />
        <div className="flex justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" variant="primary" disabled={!canSubmit} loading={create.isPending}>
            Create user
          </Button>
        </div>
      </form>
    </Modal>
  );
}
