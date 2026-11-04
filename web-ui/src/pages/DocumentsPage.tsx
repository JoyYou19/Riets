import { useRef, useState } from "react";
import { useParams } from "react-router";
import PartialReplacePanel from "../components/documents/PartialReplacePanel";
import RetrievePanel from "../components/documents/RetrievePanel";
import WriteDocumentPanel, { type WriteMode } from "../components/documents/WriteDocumentPanel";
import type { JsonObject } from "../utils/json";

interface EditorSeed {
  version: number; // bumped to remount the editor with new initial values
  mode: WriteMode;
  doc?: JsonObject;
}

export default function DocumentsPage() {
  const { name = "" } = useParams();
  const [seed, setSeed] = useState<EditorSeed>({ version: 0, mode: "insert" });
  const editorRef = useRef<HTMLDivElement>(null);

  // "Edit" on a retrieved document: load it into the editor in replace mode.
  // Changing `key` makes React throw away the old editor and create a fresh one,
  // so its useState picks up the new initial values.
  const edit = (doc: JsonObject) => {
    setSeed((s) => ({ version: s.version + 1, mode: "replace", doc }));
    editorRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
  };

  return (
    <div className="grid items-start gap-6 xl:grid-cols-2">
      <div className="space-y-6" ref={editorRef}>
        <WriteDocumentPanel key={seed.version} db={name} initialMode={seed.mode} initialDoc={seed.doc} />
        <PartialReplacePanel db={name} />
      </div>
      <RetrievePanel db={name} onEdit={edit} />
    </div>
  );
}
