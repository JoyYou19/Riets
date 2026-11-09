import { useParams } from "react-router";
import { useDatabaseConfig } from "../hooks/useDatabases";
import Loading from "../components/ui/Loading";
import ErrorMessage from "../components/ui/ErrorMessage";
import DBConfig from "../components/databases/DBConfig";

export default function DatabaseConfigPage(){
    const { name = "" } = useParams();
    const configQuery = useDatabaseConfig(name);
    return(
        <div>
            <h2 className="mb-3 text-xs font-semibold uppercase tracking-wide text-gray-500">Database configuration</h2>
                {configQuery.isLoading ? (
                    <Loading />
                ) : configQuery.loadError ? (
                    <ErrorMessage error={configQuery.loadError} prefix="Couldn't load configuration" />
                ) : configQuery.config === undefined ? (
                    <ErrorMessage error={"Configuration is undefined"} prefix="Couldn't load configuration" />
                ) : (
                    <DBConfig config={configQuery.config}/>
                )
                }
        </div>
    );
}