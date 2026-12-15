import { useParams } from "react-router";
import FieldsTable from "../components/databases/FieldsTable";
import StatusOverview from "../components/databases/StatusOverview";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useAllFields, useDatabaseStatus } from "../hooks/useDatabases";
import { ApiError } from "../api/client";

export default function DatabaseOverviewPage() {
  const { name = "" } = useParams();
  const statusQuery = useDatabaseStatus(name);
  const fieldsQuery = useAllFields(name);

  return (
    <div className="space-y-8">
      <section>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-gray-500">Status</h2>
        {statusQuery.isPending ? (
          <Loading />
        ) : statusQuery.isError ? (
          (statusQuery.error instanceof ApiError && statusQuery.error.title === "Database Not Running") ? (
          <>
          <p className="text-gray-900 ">
            Database is stopped.
          </p>
          <p className="text-sm text-gray-600">
            To see status, start the database.
          </p>
          </>
          ) : (
          <ErrorMessage error={statusQuery.error} prefix="Couldn't load status" />
          )
        ) : (
          <StatusOverview status={statusQuery.data} name={name} />
        )}
      </section>

      <section>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-gray-500">Fields</h2>
        {fieldsQuery.isPending ? (
          <Loading />
        ) : fieldsQuery.isError ? (
          <ErrorMessage error={fieldsQuery.error} prefix="Couldn't load fields" />
        ) : (
          <FieldsTable fields={fieldsQuery.data} />
        )}
      </section>
    </div>
  );
}