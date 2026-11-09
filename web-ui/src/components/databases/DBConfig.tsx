import type { DatabaseConfig } from "../../types/database";


export default function DBConfig({ config }: { config: DatabaseConfig | undefined }){

    const submit = () =>{}

    return(
        <div>
            <form
                className="space-y-3"
                onSubmit={(e) => {
                e.preventDefault();
                submit();
            }}>

            </form>
        </div>
    )
}