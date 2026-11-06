import { useRef, useState } from "react";
import { useParams } from "react-router";
import PartialReplacePanel from "../components/documents/PartialReplacePanel";
import RetrievePanel from "../components/documents/RetrievePanel";
import UploadDocumentPanel from "../components/documents/UploadDocumentPanel";
import WriteDocumentPanel, { type WriteMode } from "../components/documents/WriteDocumentPanel";
import type { JsonObject } from "../utils/json";

interface EditorSeed {
  version: number;
  mode: WriteMode;
  doc?: JsonObject;
}

export default function DocumentsPage() {
  const { name = "" } = useParams();
  const [seed, setSeed] = useState<EditorSeed>({ version: 0, mode: "insert" });
  const editorRef = useRef<HTMLDivElement>(null);

  const edit = (doc: JsonObject) => {
    setSeed((s) => ({ version: s.version + 1, mode: "replace", doc }));
    editorRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
  };

  return (
    <div className="grid items-start gap-6 xl:grid-cols-2">
      <div className="space-y-6" ref={editorRef}>
        {/* <p className="mt-0.5 text-xs text-gray-500 p-1">Inserts/upserts/replaces must be valid JSON objects, or arrays of objects, where each object is a document that contains the id field specified in the databse policy, unless AutoID is set.</p> */}
        <UploadDocumentPanel db={name} />
        <WriteDocumentPanel key={seed.version} db={name} initialMode={seed.mode} initialDoc={seed.doc} />
        <PartialReplacePanel db={name} />
      </div>
      <div className="space-y-6">
        <RetrievePanel db={name} onEdit={edit} />
      </div>
    </div>
  );
}
