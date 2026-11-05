import { useState } from "react";
import Button from "../ui/Button";
import Panel from "../ui/Panel";

interface Props {
    db: string;
}

export default function UploadDocumentPanel({ db }: Props) {
    const [fileCount, setFileCount] = useState(0);
    const [files, setFiles] = useState<FileList | null>(null);

    return(
        <Panel
        title="Upload documents"
        >
            <form onSubmit={(e) => {
                      e.preventDefault();
                      submitFiles(db, files);
                    }}
                    className="flex gap-2">
                <input id="fileInput" type="file" accept=".json" multiple={true} onChange={(event) => {
                    setFileCount(event.target.files?.length ?? 0);
                    setFiles(event.target.files);
                }} />
                <Button type="submit" variant="primary" disabled={fileCount === 0}>
                    Upload
                </Button>
            </form>
        </Panel>
    )
}
function submitFiles(db: string, files: FileList | null) {}