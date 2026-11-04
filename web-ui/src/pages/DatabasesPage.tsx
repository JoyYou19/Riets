import { useState } from "react";
import CreateDatabaseDialog from "../components/databases/CreateDatabaseDialog";
import DatabaseList from "../components/databases/DatabaseList";
import PageHeader from "../components/layout/PageHeader";
import Button from "../components/ui/Button";
import EmptyState from "../components/ui/EmptyState";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useDatabaseList } from "../hooks/useDatabases";

export default function DatabasesPage() {
  const databases = useDatabaseList();
  const [creating, setCreating] = useState(false);

  const newButton = (
    <Button variant="primary" onClick={() => setCreating(true)}>
      New database
    </Button>
  );

  return (
    <div className="px-4 py-6 sm:px-8">
      <PageHeader title="Databases" description="Create, start and stop databases." actions={newButton} />

      {databases.isPending ? (
        <Loading />
      ) : databases.isError ? (
        <ErrorMessage error={databases.error} prefix="Couldn't load databases" />
      ) : databases.data.length === 0 ? (
        <EmptyState title="No databases yet" action={newButton}>
          Create one to start indexing documents.
        </EmptyState>
      ) : (
        <DatabaseList databases={databases.data} />
      )}

      {creating && <CreateDatabaseDialog onClose={() => setCreating(false)} />}
    </div>
  );
}
