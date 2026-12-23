import { useParams } from "react-router";
import FieldsTable from "../components/databases/FieldsTable";
import StatusOverview from "../components/databases/StatusOverview";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useAllFields, useCheckDatabase, useDatabaseStatus, useRepairDatabase } from "../hooks/useDatabases";
import { ApiError } from "../api/client";

export default function DatabaseOverviewPage() {
  const { name = "" } = useParams();
  const statusQuery = useDatabaseStatus(name);
  const fieldsQuery = useAllFields(name);
  const checkQuery = useCheckDatabase(name);
  const repairQuery = useRepairDatabase(name);
  
  return (
    <div className="space-y-8">
      <section>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Status</h2>
        {statusQuery.isPending ? (
          <Loading />
        ) : statusQuery.isError ? (
          (statusQuery.error instanceof ApiError && statusQuery.error.title === "Database Not Running") ? (
          <>
          <p className="text-fg ">
            Database is stopped.
          </p>
          <p className="text-sm text-fg-soft">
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
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Problems</h2>
        {checkQuery.isPending ? (
          <Loading />
        ) : checkQuery.isError ? (
          (checkQuery.error instanceof ApiError && checkQuery.error.title === "Conflict") ? (
          <>
          <p className="text-fg ">
            Database is running.
          </p>
          <p className="text-sm text-fg-soft">
            To see problems, stop the database.
          </p>
          </>
          ) : (
          <ErrorMessage error={checkQuery.error} prefix="Couldn't load problems" />
          )
        ) : (
          <div>{JSON.stringify(checkQuery.data, null, 2)}</div>
        )}
      </section>
      <section>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Fields</h2>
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