import { useState } from "react";
import { useNavigate } from "react-router";
import { useCreateDatabase } from "../../hooks/useDatabases";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import Input from "../ui/Input";
import Modal from "../ui/Modal";

// NOTE: match the server's naming rules. This check is only for quick feedback;
// the server must validate names too.
const NAME_RE = /^[A-Za-z0-9_-]{1,64}$/;

export default function CreateDatabaseDialog({ onClose }: { onClose: () => void }) {
  const [name, setName] = useState("");
  const [shard_count, setShardCount] = useState(4);

  const action = useCreateDatabase();
  const navigate = useNavigate();

  const trimmed = name.trim();
  const valid = NAME_RE.test(trimmed);

  return (
    <Modal title="New database" onClose={onClose}>
      <form
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (!valid) return;
          action.mutate(
            { name: trimmed, shard_count },
            {
              onSuccess: () => {
                onClose();
                navigate(`/databases/${encodeURIComponent(trimmed)}`);
              },
            },
          );
        }}
      >
        <Input
          label="Name"
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="database"
          autoFocus
          hint="Letters, digits, _ and - only"
          error={trimmed && !valid ? "Letters, digits, _ and - only (max 64)" : undefined}
        />
        <label htmlFor="shard-count" className="mb-1 block text-sm font-medium text-fg-soft">
          Shard count
        </label>
        <input
          type="number"
          min="1"
          max="128"
          id="shard-count"
          value={shard_count}
          onChange={(e) => setShardCount(Number(e.target.value))}
          className={`w-36 font-mono rounded-md border border-line-strong bg-surface px-3 py-2 text-sm outline-none focus:ring-2 focus:ring-accent`}
        />
        <ErrorMessage error={action.error} />
        <div className="flex justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" variant="primary" disabled={!valid} loading={action.isPending}>
            Create
          </Button>
        </div>
      </form>
    </Modal>
  );
}
