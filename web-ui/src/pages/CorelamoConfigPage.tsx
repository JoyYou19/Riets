export default function CorelamoConfigPage(){

    return(
        <form className="rounded-lg border border-gray-200 bg-white m-4">
            <header className="flex flex-wrap items-center justify-between gap-3 border-b border-gray-200 px-4 py-3">
                <h2 className="text-sm font-semibold text-gray-900">Corelamo configuration</h2>
            </header>
            <div className="space-y-6 p-4">
                embedding-max-chars = "4096"<br/>
                pretty = "true"<br/>
                embedding-model = "snowflake-arctic-embed-m"<br/>
                max_payload_size = "1024"<br/>
                port = "6006"<br/>
                name = "corelamo"<br/>
                embedding-runtime = ""<br/>
                format = "json"<br/>
                embedding-instances = "1"<br/>
                host = "0.0.0.0"<br/>
                embedding-max-tokens = "512"<br/>
                root-path = "/tmp/corelamo"<br/>
                embedding-device = "auto"<br/>
                max_request_timeout = "240"<br/>
                auth = "true"<br/>
                embedding-batch-size = "64"<br/>
            </div>
        </form>
    );
}