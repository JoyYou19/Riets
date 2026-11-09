import { useParams } from "react-router";
import { useDatabasePolicy } from "../hooks/useDatabases";
import Loading from "../components/ui/Loading";
import ErrorMessage from "../components/ui/ErrorMessage";

export default function PolicyPage(){
    const { name = "" } = useParams();
    const policyQuery = useDatabasePolicy(name);
    return(
        <div>
            <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-gray-500">Database policy</h2>
                {policyQuery.isLoading ? (
                    <Loading />
                ) : policyQuery.loadError ? (
                    <ErrorMessage error={policyQuery.loadError} prefix="Couldn't load policy" />
                ) : (
                    <p>{JSON.stringify(policyQuery.policy, null, 2)}</p>
                )}
        </div>
    );
}