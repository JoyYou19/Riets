import { useState } from "react";
import { useUpdatePassword } from "../../hooks/useUsers";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import Input from "../ui/Input";
import Modal from "../ui/Modal";

export default function ChangePasswordDialog({ username, onClose }: { username: string; onClose: () => void }) {
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const update = useUpdatePassword();

  const mismatch = confirm !== "" && confirm !== password;
  const canSubmit = password !== "" && password === confirm;

  return (
    <Modal title={`Change password for ${username}`} onClose={onClose}>
      <form
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (canSubmit) update.mutate({ username, password }, { onSuccess: onClose });
        }}
      >
        <Input
          label="New password"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="new-password"
          autoFocus
        />
        <Input
          label="Confirm password"
          type="password"
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
          autoComplete="new-password"
          error={mismatch ? "Passwords don't match" : undefined}
        />
        <ErrorMessage error={update.error} />
        <div className="flex justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" variant="primary" disabled={!canSubmit} loading={update.isPending}>
            Change password
          </Button>
        </div>
      </form>
    </Modal>
  );
}
