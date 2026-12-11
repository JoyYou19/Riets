import { useEffect, useRef, useState } from "react";
import { useLocation, useParams } from "react-router";
import PartialReplacePanel from "../components/documents/PartialReplacePanel";
import RetrievePanel from "../components/documents/RetrievePanel";
import UploadDocumentPanel from "../components/documents/UploadDocumentPanel";
import WriteDocumentPanel, { type WriteMode } from "../components/documents/WriteDocumentPanel";
import type { JsonObject } from "../utils/json";
import type { RetrieveDocument } from "../types/document";

interface EditorSeed {
  version: number;
  mode: WriteMode;
  doc?: JsonObject;
  doc_id?: string;
}

export default function DocumentsPage() {
  const { name = "" } = useParams();
  const [seed, setSeed] = useState<EditorSeed>({ version: 0, mode: "insert" });
  const editorRef = useRef<HTMLDivElement>(null);

  const edit = (doc: RetrieveDocument) => {
    setSeed((s) => ({ version: s.version + 1, mode: "replace", doc: doc.data, doc_id: doc.id }));
    editorRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
  };

  const location = useLocation();
  const editState = location.state as
    | { mode: "replace"; doc: JsonObject; doc_id: string }
    | undefined;

  useEffect(() => {
    if (editState?.doc) {
      setSeed((s) => ({
        version: s.version + 1,
        mode: "replace",
        doc: editState.doc,
        doc_id: editState.doc_id,
      }));
      editorRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }, [editState]);

  return (
    <div className="grid items-start gap-6 xl:grid-cols-2">
      <div className="space-y-6" ref={editorRef}>
        <UploadDocumentPanel db={name} />
        <WriteDocumentPanel key={seed.version} db={name} initialMode={seed.mode} initialDoc={seed.doc} doc_id={seed.doc_id} />
        <PartialReplacePanel db={name} />
      </div>
      <div className="space-y-6">
        <RetrievePanel db={name} onEdit={edit} />
      </div>
    </div>
  );
}
