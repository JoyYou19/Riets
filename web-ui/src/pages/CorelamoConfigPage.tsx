import EmptyState from "../components/ui/EmptyState";

export default function CorelamoConfigPage(){

    return(
        <div className="p-4">
            <h2 className="text-xs font-semibold text-muted uppercase tracking-vide mb-3">Corelamo configuration</h2>
            <EmptyState title="This interface is a work in progress. For now to see Corelamo configuration, go to ./corelamo-data/corelamo/CorelamoSettings.toml"/>
        </div>
    );
}