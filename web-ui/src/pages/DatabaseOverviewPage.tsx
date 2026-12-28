import { useParams } from "react-router";
import FieldsTable from "../components/databases/FieldsTable";
import StatusOverview from "../components/databases/StatusOverview";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import { useAllFields, useCheckDatabase, useDatabaseList, useDatabaseStatus, useRepairDatabase} from "../hooks/useDatabases";
import CheckDB from "../components/databases/CheckDB";
import EmptyState from "../components/ui/EmptyState";

export default function DatabaseOverviewPage() {
  const { name = "" } = useParams();
  const { data: databases } = useDatabaseList();
  const database = databases?.find((db) => db.name === name);
  const statusQuery = useDatabaseStatus(name);
  const fieldsQuery = useAllFields(name);
  const checkQuery = useCheckDatabase(name);
  const repairQuery=useRepairDatabase(name);

  // const fakeActions=["Action one aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","Action two yo","whatahaahhshfhshf","thing thing thing thing"]

  return (
    <div className="space-y-8">
      <section>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Status</h2>
        {database?.running === false ? (
          <p className="text-sm text-fg-soft">To see status, start the database.</p>
        ) : statusQuery.isPending ? (
          <Loading />
        ) : statusQuery.isError ? (
          <ErrorMessage error={statusQuery.error} prefix="Couldn't load status" />
        ) : (
          <StatusOverview status={statusQuery.data} name={name} />
        )}
      </section>
      <section>
        {database?.running === true ? (
          <>
          <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Problems</h2>
          <p className="text-sm text-fg-soft">To check database for problems, stop the database.</p>
          </>
        ) : checkQuery.isPending ? (
          <>
          <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Problems</h2>
          <Loading />
          </>
        ) : checkQuery.isError ? (
          <>
          <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Problems</h2>
          <ErrorMessage error={checkQuery.error} prefix="Couldn't load problems" />
          </>
        ) : (
          <CheckDB onRepair={repairQuery.mutate} check={checkQuery.data} db_name={name}/>           
        )}
      </section>
      <section>
        {repairQuery.isPending ? (
          <>
          <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Repairs</h2>
          <Loading/>
          </>
        ) : repairQuery.isError ?(
          <>
          <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Repairs</h2>
          <ErrorMessage error={repairQuery.error} prefix="Couldn't load repairs" />
          </>
        ) : repairQuery.data ?(
          <>
          <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Repairs</h2>
          {
          // fakeActions.length>0 ?
          repairQuery.data.data.actions.length>0 ?
            (<div className="rounded-lg border border-line bg-surface gap-2 py-1">
              {
              // fakeActions.map((a,i)=>(
              repairQuery.data.data.actions.map((a, i)=>(
                <div key={i} className={`text-fg-soft font-mono text-xs px-4 py-3 ${i!=0 ? "border-t border-line" : ""}`}>
                {a}
                </div>
              ))}
              <div className="border-t border-line px-4 pb-3 pt-4 text-xs font-semibold text-fg">{repairQuery.data.data.shards_rebuilding} shards rebuilding</div>
            </div>)
            :
            (
              <EmptyState title="No repairs have been done"/>
            )
          }
          </>
        ) : (
          <></>
        )}
     </section>
      <section>
        <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-muted">Fields</h2>
        {database?.running === false ? (
          <p className="text-sm text-fg-soft">Fields are available when the database is running.</p>
        ) : fieldsQuery.isPending ? (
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