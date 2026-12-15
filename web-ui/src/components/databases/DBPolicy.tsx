import { useState } from "react";
import { useDatabasePolicy } from "../../hooks/useDatabases";
import type { Policy, FieldType, Tokenizer, StemLang, CharFilter, FieldPolicy, PolicyNode, DocumentPolicy, DateFormat } from "../../types/database";
import { EXACT_MODES, FIELD_TYPES, STEM_LANGS, TOKENIZERS, DATE_FORMATS } from "../../types/database";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import SuccessMessage from "../ui/SuccessMessage";
import { parseIds, spaceStringArray } from "../../utils/json";

interface Props {
  db_policy: Policy;
  db: string;
}

const inputClass ="rounded-md border border-gray-300 bg-white px-2 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500 invalid:border-red-400";
const labelClass="block text-sm text-gray-700";

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export default function DBPolicy({ db_policy, db }: Props) {
  const { save, isSaving, saveError } = useDatabasePolicy(db);
  const [policy, setPolicy] = useState(db_policy);
  const [justSaved, setJustSaved] = useState(false);

  const [newField, setNewField]=useState("");
  const [newFieldKind, setNewFieldKind]=useState<NodeMode>("field");
  const [addFieldResult, setAddFieldResult]=useState<null | string>(null);
  const [addFieldError, setAddFieldError]=useState<null | string>(null);

  const [newAnalyzer, setNewAnalyzer]=useState("");
  const [addAnalyzerResult, setAddAnalyzerResult]=useState<null | string>(null);
  const [addAnalyzerError, setAddAnalyzerError]=useState<null | string>(null);
  const [stopwords, setStopwords]=useState<Record<string, string>>({});
  const [stopwordsCustom, setStopwordsCustom]=useState<Record<string, boolean>>({});
  const [literalSymbols, setLiteralSymbols]=useState<Record<string, string>>({});

  const [selectedCharFilter, setSelectedCharFilter]=useState<Record<string, CharFilter|undefined>>({});

  const [prevPolicy, setPrevPolicy] = useState(db_policy);

  const defaultPolicy:Policy={
    "analyzers": {
      "$default": {
        "tokenizer": "word_delimiter",
        "stemming": "english",
        "lowercase": true,
        "ascii_folding": false,
        "stopwords": null,
        "min_length": 1,
        "max_length": 40,
        "preserve_original": true,
        "literal_symbols": [
          "_"
        ],
        "char_filters": []
      }
    },
    "document": {
      "body": {
        "$type": "text"
      },
      "id": {
        "$type": "id_auto"
      },
      "title": {
        "$type": "text",
        "$weight": {
          "min": 65,
          "max": 90
        }
      },
      "year": {
        "$type": "int",
        "$searchable": true
      }
    }
  }

  if (db_policy !== prevPolicy) {
    setPrevPolicy(db_policy);
    if (same(policy, prevPolicy)) setPolicy(db_policy);
  }

  const literalSymbolsDirty = Object.entries(literalSymbols).some(([name, text]) => {
    if (!policy.analyzers[name]) return false;

    const saved = db_policy.analyzers[name]?.literal_symbols ?? [];
    return !same(parseIds(text), saved);
  });

  const stopwordsDirty = Object.entries(stopwordsCustom).some(([name, isCustom]) => {
    if (!isCustom || !policy.analyzers[name]) return false;

    const text = stopwords[name] ?? spaceStringArray(
      Array.isArray(policy.analyzers[name].stopwords) ? policy.analyzers[name].stopwords : [],
    );
    return !same(parseIds(text), db_policy.analyzers[name]?.stopwords);
  });

  const dirty = !same(policy, db_policy) || literalSymbolsDirty || stopwordsDirty;

  const update = (change: (draft: Policy) => void) => {
    setJustSaved(false);
    setPolicy((prev) => {
      const next = structuredClone(prev);
      change(next);
      return next;
    });
  };

  function addField(name: string) {
    const fieldName = name.trim();
    if (!fieldName) return;
    if (policy.document[fieldName]) {
      setAddFieldError(`Field ${fieldName} already exists`);
      return;
    }
    update((draft) => {
      draft.document[fieldName] = newNode(newFieldKind, "none");
    });
    setNewField("");
    setAddFieldError(null);
    setAddFieldResult(`Added field ${fieldName}.`);
  }

  function addAnalyzer(name: string) {
    const analyzerName = name.trim();
    if (!analyzerName) return;
    if (policy.analyzers[analyzerName]) {
      setAddAnalyzerError(`Analyzer ${analyzerName} already exists`);
      return;
    }
    update((draft) => {
      draft.analyzers[analyzerName] = {};
    });
    setNewAnalyzer("");
    setAddAnalyzerError(null);
    setAddAnalyzerResult(`Added analyzer ${analyzerName}.`);
  }


    
  return(
    <form
        className="rounded-lg border border-gray-200 bg-white"
        onSubmit={(e) => {
        e.preventDefault();
        const policyToSave = structuredClone(policy);
        Object.entries(literalSymbols).forEach(([name, symbols]) => {
          const analyzer = policyToSave.analyzers[name];
          if (analyzer) analyzer.literal_symbols = parseIds(symbols);
        });
        Object.entries(stopwordsCustom).forEach(([name, isCustom]) => {
          const analyzer = policyToSave.analyzers[name];
          if (analyzer && isCustom) {
            const text = stopwords[name] ?? spaceStringArray(
              Array.isArray(analyzer.stopwords) ? analyzer.stopwords : [],
            );
            analyzer.stopwords = parseIds(text);
          }
        });
        save(policyToSave, {
          onSuccess: () => {
            setPolicy(policyToSave);
            setLiteralSymbols({});
            setStopwords({});
            setStopwordsCustom({});
            setJustSaved(true);
          },
        });
        }}
    >
      <header className="flex flex-wrap items-center justify-between gap-3 border-b border-gray-200 px-4 py-3">
        <div>
            <h2 className="text-sm font-semibold text-gray-900">Database policy</h2>
            {dirty && <p className="text-xs text-amber-700">Unsaved changes</p>}
        </div>
        <div className="flex gap-2">
            {((!same(policy, defaultPolicy)&&!same(defaultPolicy, db_policy))||literalSymbolsDirty||stopwordsDirty) && (
            <Button onClick={() =>{ setPolicy(defaultPolicy); setAddFieldResult(null); setAddFieldError(null); setLiteralSymbols({}); setStopwords({}); setStopwordsCustom({});}} disabled={isSaving}>
              Reset to default policy
            </Button>
            )}
            {dirty && (
            <Button onClick={() =>{ setPolicy(db_policy); setAddFieldResult(null); setAddFieldError(null); setLiteralSymbols({}); setStopwords({}); setStopwordsCustom({});}} disabled={isSaving}>
              Discard
            </Button>
            )}
            <Button type="submit" variant="primary" disabled={!dirty} loading={isSaving}>
              Save
            </Button>
        </div>
      </header>
      <div className="space-y-6 p-4">
        <ErrorMessage error={saveError} prefix="Couldn't save policy" />
        {justSaved && !dirty && 
          <SuccessMessage>
            Policy saved.
            <p className="text-xs font-mono">
              Reindex to apply changes.
            </p>
          </SuccessMessage>
        }
        <section className="space-y-4">
          <div>
            <h2 className="text-sm font-semibold text-gray-900">Document fields</h2>
            <p className="mt-1 text-sm text-gray-500">Configure the type and search behavior for each field.</p>
          </div>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-3">
            {Object.entries(policy.document).map(([field, node]) => (
              <FieldCard key={field} path={[field]} node={node} analyzers={Object.keys(policy.analyzers)} update={update} />
            ))}
          </div>
          <div className="flex-col flex-wrap p-4">
            <label htmlFor="add_field" className={`${labelClass} mb-1`}>Add field</label>
            <div className="flex min-w-0 flex-nowrap items-center gap-3">
              <input id="add_field" value={newField} onChange={(e) => { setNewField(e.target.value); setAddFieldError(null); setAddFieldResult(null); }} type="text" className={`${inputClass} min-w-0 flex-1`} />
              <KindSelect value={newFieldKind} onChange={setNewFieldKind} label="Kind of new field" />
              <Button variant="primary" className="shrink-0" onClick={() => addField(newField)} disabled={newField.trim() === ""}>Add field</Button>
              {addFieldError && <div className="shrink-0"><ErrorMessage error={addFieldError} prefix="Field already exists" /></div>}
              {addFieldResult && <div className="shrink-0"><SuccessMessage>Field added.</SuccessMessage></div>}
            </div>
          </div>
        </section>
        <section className="space-y-4 border-t border-gray-200 pt-6">
          <div>
            <h2 className="text-sm font-semibold text-gray-900">Analyzers</h2>
            <p className="mt-1 text-sm text-gray-500">Available analyzer configurations for this database.</p>
          </div>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-3">
            {Object.entries(policy.analyzers).map(([name, analyzer]) => {
              const selectedStopwords =
                stopwords[name] ??
                spaceStringArray(Array.isArray(analyzer.stopwords) ? analyzer.stopwords : []);
              const isStopwordsCustom =
                stopwordsCustom[name] ?? Array.isArray(analyzer.stopwords);
              const selectedLiteralSymbols= literalSymbols[name] ?? (analyzer.literal_symbols === undefined ? "" : spaceStringArray(analyzer.literal_symbols));
              return(
              <div key={name} className="min-w-0 rounded-xl border border-gray-200 p-4">
                <div className="mb-4 flex min-w-0 items-center justify-between gap-3 border-b border-gray-100 pb-3">
                  <p className="mb-2 break-all text-sm font-semibold text-gray-900">{name}</p>
                  {name!="$default"&&<Button variant="ghost" size="sm" className="shrink-0" onClick={() => update((draft) => { delete draft.analyzers[name]; })}>✕</Button>}
                </div>
                <div className="space-y-3">
                  <div className="flex items-center justify-between gap-3">
                    <label className={labelClass}>Tokenizer</label>
                    <select
                      className={`${inputClass} w-36 max-w-full`}
                      value={analyzer.tokenizer === undefined ? "word_delimiter" as Tokenizer: analyzer.tokenizer}
                      onChange={(e) => {
                        const tokenizer = e.currentTarget.value as Tokenizer;
                        update((draft) => { draft.analyzers[name].tokenizer = tokenizer; });
                      }}
                    >
                      {TOKENIZERS.map((type) => <option key={type} value={type}>{type}</option>)}
                    </select>
                  </div>                  
                  <div className="flex items-center justify-between gap-3">
                    <label className={labelClass}>Stemming</label>
                    <select
                      className={`${inputClass} w-36 max-w-full`}
                      value={analyzer.stemming===null? "none" : analyzer.stemming}
                      onChange={(e) => {
                        const stem = e.currentTarget.value == "none" ? null : e.currentTarget.value as StemLang;
                        update((draft) => { draft.analyzers[name].stemming = stem; });
                      }}
                    >
                      <option key="none" value="none">None</option>
                      {STEM_LANGS.map((type) => <option key={type} value={type}>{type}</option>)}
                    </select>
                  </div>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Lowercase</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={analyzer.lowercase === undefined ? true : analyzer.lowercase} onChange={(e) => {
                      const lowercase = e.currentTarget.checked;
                      update((draft) => { draft.analyzers[name].lowercase = lowercase; });
                    }} />
                  </label>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Ascii folding</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={analyzer.ascii_folding === undefined ? false : analyzer.ascii_folding} onChange={(e) => {
                      const ascii = e.currentTarget.checked;
                      update((draft) => { draft.analyzers[name].ascii_folding = ascii; });
                    }} />
                  </label>
                  <div className="flex items-center justify-between gap-3">
                    <label className={labelClass}>Stopwords</label>
                    <select
                      className={`${inputClass} w-36 max-w-full`}
                      value={
                        isStopwordsCustom
                          ? "Custom"
                          : typeof analyzer.stopwords === "string"
                            ? analyzer.stopwords
                            : "None"
                      }
                      onChange={(e) => {
                        const stops = e.currentTarget.value;
                        if (stops === "Custom") {
                          setStopwordsCustom((previous) => ({ ...previous, [name]: true }));
                        } else {
                          setStopwordsCustom((previous) => ({ ...previous, [name]: false }));
                          update((draft) => {
                            if (stops === "None") {
                              draft.analyzers[name].stopwords= null;
                            } else {
                              draft.analyzers[name].stopwords = stops as StemLang;
                            }
                          });
                        }
                      }}
                    >
                      <option key="None" value="None">None</option>
                      <option key="Custom" value="Custom">Custom</option>
                      {STEM_LANGS.map((type) => <option key={type} value={type}>{type}</option>)}
                    </select>
                  </div>
                  <input hidden={!isStopwordsCustom} className={`${inputClass} w-full`} value={selectedStopwords} onChange={(e) => {const value = e.currentTarget.value;setStopwords((previous)=>({...previous,[name]: value}))}} />
                  <div className="flex items-start justify-between gap-3">
                    <span className={labelClass}>Length</span>
                    <div className="space-y-2">
                      <div className="flex items-center gap-2">
                        <label className="w-8 text-xs text-gray-500">Min</label>
                        <input className={`${inputClass} w-20`} type="number" min={0} max={analyzer.max_length} value={analyzer.min_length === undefined ? 1 : analyzer.min_length} onChange={(e) => {
                          const min = Number(e.currentTarget.value);
                          update((draft) => { draft.analyzers[name].min_length = min; });
                        }} />
                      </div>
                      <div className="flex items-center gap-2">
                        <label className="w-8 text-xs text-gray-500">Max</label>
                        <input className={`${inputClass} w-20`} type="number" min={analyzer.min_length === undefined ? 1 : analyzer.min_length} value={analyzer.max_length === undefined ? 40 : analyzer.max_length} onChange={(e) => {
                          const max = Number(e.currentTarget.value);
                          update((draft) => { draft.analyzers[name].max_length = max; });
                        }} />
                      </div>
                    </div>
                  </div>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Preserve original</span>
                    <input className="size-4 accent-blue-600" type="checkbox" checked={analyzer.preserve_original === undefined ? true : analyzer.preserve_original} onChange={(e) => {
                      const original = e.currentTarget.checked;
                      update((draft) => { draft.analyzers[name].preserve_original = original; });
                    }} />
                  </label>
                  <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                    <span>Literal symbols</span>
                    <input className={`${inputClass}`} value={selectedLiteralSymbols} onChange={(e) => {const value = e.currentTarget.value;setLiteralSymbols((previous)=>({...previous,[name]: value}))}} />
                  </label>
                  <div className="flex flex-col gap-1 text-sm text-gray-700">
                    <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
                      <span>Char filters</span>
                      <div className=" flex gap-2">
                        <select
                          className={`${inputClass} w-36 max-w-full`}
                          onChange={(e) => {
                              const value = (() => {
                                switch (e.currentTarget.value) {
                                  case "html":
                                    return { html_strip: {} };
                                  case "markdown":
                                    return { markdown_strip: {} };
                                  case "pattern":
                                    return { pattern_replace: {
                                                pattern:"",
                                                replacement:""
                                              }
                                            };
                                  default:
                                    return undefined;
                                }
                              })();
                              setSelectedCharFilter((previous) => ({ ...previous, [name]: value }))
                            }
                          }
                        > 
                          <option key="none" value="none">Select filter</option>
                          <option key="html" value="html">Html strip</option>
                          <option key="markdown" value="markdown">Markdown strip</option>
                          <option key="pattern" value="pattern">Pattern replace</option>
                        </select>
                        <Button variant="secondary" className="shrink-0" disabled={selectedCharFilter[name]===undefined} onClick={() =>{ update((draft) => { selectedCharFilter[name]!==undefined && draft.analyzers[name].char_filters?.push(selectedCharFilter[name]); })}}>Add</Button>
                      </div>
                    </label>
                    <div className="flex flex-col items-start space-y-1 px-2">
                      {policy.analyzers[name].char_filters?.map((filter, i)=>{
                        switch(Object.keys(filter)[0]){
                          case "html_strip":
                            return (
                              <div className="w-full rounded-lg p-2 border-gray-200 border">
                                <button className="hover:line-through" key={i} onClick={()=>{update((draft) => { draft.analyzers[name].char_filters?.splice(i, 1); })}}>
                                  HTML strip
                                </button>
                              </div>
                            )
                          case "markdown_strip":
                            return (
                              <div className="w-full rounded-lg p-2 border-gray-200 border">
                                <button className="hover:line-through" key={i} onClick={()=>{update((draft) => { draft.analyzers[name].char_filters?.splice(i, 1); })}}>
                                  Markdown strip
                                </button>
                              </div>
                            )
                          case "pattern_replace":
                            return (
                              <div className="flex flex-col items-start gap-1 w-full rounded-lg p-2 border-gray-200 border">
                                <button className="hover:line-through" key={i} onClick={()=>{update((draft) => { draft.analyzers[name].char_filters?.splice(i, 1); })}}>
                                  Pattern replace
                                </button>
                                <div className="pl-2 flex items-center gap-2">
                                    <label>Pattern:</label>
                                    <input className={`${inputClass} w-20`} 
                                      onChange={(e)=>{
                                        const value= e.currentTarget.value;
                                        if (!("pattern_replace" in filter)) return null;
                                        const pattern_replace:CharFilter={ pattern_replace: {
                                                pattern:value,
                                                replacement:filter.pattern_replace.replacement
                                              }
                                            };
                                        update((draft) => {
                                          const filters = draft.analyzers[name].char_filters;
                                          if (!filters) return;

                                          filters[i] = pattern_replace;
                                        });
                                      }}
                                    />
                                  
                                    <label>Replacement:</label>
                                    <input className={`${inputClass} w-20`}/>
                                </div>
                              </div>
                            )
                          default:
                            return (<></>);
                        }
                      })}
                    </div>
                  </div>
                </div>
              </div>
            )})}
          </div>
          <div className="flex-col flex-wrap p-4 ">
            <label htmlFor="add_analyzer" className={`${labelClass} mb-1`}>Add analyzer</label>
            <div className="flex min-w-0 flex-nowrap items-center gap-3">
              <input id="add_analyzer" value={newAnalyzer} onChange={(e) => { setNewAnalyzer(e.target.value); setAddAnalyzerError(null); setAddAnalyzerResult(null); }} type="text" className={`${inputClass} min-w-0 flex-1`} />
              <Button variant="primary" className="shrink-0" onClick={() => addAnalyzer(newAnalyzer)} disabled={newAnalyzer.trim() === ""}>Add analyzer</Button>
              {addAnalyzerError && <div className="shrink-0"><ErrorMessage error={addAnalyzerError} prefix="Analyzer already exists" /></div>}
              {addAnalyzerResult && <div className="shrink-0"><SuccessMessage>Analyzer added.</SuccessMessage></div>}
            </div>
          </div>
        </section>
      </div>
    </form>
  )
}
// export type CharFilter =
//   | { html_strip: Record<string, never> }
//   | { markdown_strip: Record<string, never> }
//   | {
//       pattern_replace: {
//         pattern: string;
//         replacement: string;
//       };
//     };

// export type Analyzers =Record<string, Analyzer>;
// export interface Analyzer{
//     tokenizer?: Tokenizer,
//     stemming?: StemLang,
//     lowercase?: boolean,
//     ascii_folding?: boolean,
//     stopwords?: StemLang|string[]|null,
//     min_length?: number,
//     max_length?: number,
//     preserve_original?: boolean,
//     literal_symbols?: string[],
//     char_filters?: CharFilter[]
// }
type Path = string[];
type NodeMode = "field" | "list";

function isField(node: PolicyNode): node is FieldPolicy {
  return !Array.isArray(node);
}

/** A fresh node of the chosen kind. */
function newNode(kind: NodeMode, type: FieldType): PolicyNode {
  return kind === "field" ? { $type: type } : [{}];
}

function KindSelect({ value, onChange, label }: { value: NodeMode; onChange: (k: NodeMode) => void; label: string }) {
  return (
    <select
      aria-label={label}
      className={`${inputClass} w-40 shrink-0`}
      value={value}
      onChange={(e) => onChange(e.currentTarget.value === "list" ? "list" : "field")}
    >
      <option value="field">Field</option>
      <option value="list">Parent field</option>
    </select>
  );
}

function modeOf(node: PolicyNode): NodeMode {
  return isField(node) ? "field" : "list";
}

function subfieldsOf(node: PolicyNode): DocumentPolicy | undefined {
  return isField(node) ? undefined : node[0];
}

function parentAt(doc: DocumentPolicy, path: Path): DocumentPolicy | undefined {
  let current: DocumentPolicy | undefined = doc;
  for (const key of path.slice(0, -1)) {
    const node: PolicyNode | undefined = current?.[key];
    current = node === undefined ? undefined : subfieldsOf(node);
    if (!current) return undefined;
  }
  return current;
}

interface FieldCardProps {
  path: Path;
  node: PolicyNode;
  analyzers: string[];
  update: (change: (draft: Policy) => void) => void;
}

function FieldCard({ path, node, analyzers, update }: FieldCardProps) {
  const name = path[path.length - 1];
  const mode = modeOf(node);
  const nested = path.length > 1;
  const [newSub, setNewSub] = useState("");
  const [newSubKind, setNewSubKind] = useState<NodeMode>("field");
  const [subError, setSubError] = useState<string | null>(null);

  const setNode = (next: PolicyNode | undefined) =>
    update((draft) => {
      const parent = parentAt(draft.document, path);
      if (!parent) return;
      if (next === undefined) delete parent[name];
      else parent[name] = next;
    });

  const editField = (change: (f: FieldPolicy) => void) =>
    update((draft) => {
      const target = parentAt(draft.document, path)?.[name];
      if (target && isField(target)) change(target);
    });

  const addSubfield = () => {
    const sub = newSub.trim();
    if (!sub) return;
    const subs = subfieldsOf(node);
    if (subs?.[sub]) {
      setSubError(`Field ${sub} already exists`);
      return;
    }
    update((draft) => {
      const target = parentAt(draft.document, path)?.[name];
      const container = target && subfieldsOf(target);
      if (container) container[sub] = newNode(newSubKind, "text");
    });
    setNewSub("");
    setSubError(null);
  };

  const subfields = subfieldsOf(node);

  return (
    <div
      className={`min-w-0 rounded-xl border border-gray-200 bg-white p-4 ${
        mode !== "field" && !nested ? "sm:col-span-2 xl:col-span-3" : ""
      }`}
    >
      <div className="mb-4 flex min-w-0 items-center justify-between gap-3 border-b border-gray-100 pb-3">
        <p className="min-w-0 break-all text-sm font-semibold text-gray-900">
          {path.length > 1 && <span className="font-normal text-gray-400">{path.slice(0, -1).join("/")}/</span>}
          {name}
          {mode === "list" && <span className="ml-1 font-normal text-gray-400">[ ]</span>}
        </p>
        <Button variant="ghost" size="sm" className="shrink-0" onClick={() => setNode(undefined)}>✕</Button>
      </div>

      <div className="space-y-3">
        {isField(node) && (
          <>
            <div className="flex items-center justify-between gap-3">
              <label className={labelClass}>Type</label>
              <select
                className={`${inputClass} w-36`}
                value={node.$type}
                onChange={(e) => {
                  const value = e.currentTarget.value as FieldType;
                  editField((f) => { f.$type = value; });
                }}
              >
                {FIELD_TYPES.map((type) => <option key={type} value={type}>{type}</option>)}
              </select>
            </div>
            {
              node.$type==="date" &&
              <div className="flex items-center justify-between gap-3">
                <label className={labelClass}>Format</label>
                <select
                  className={`${inputClass} w-36`}
                  value={node.$format}
                  onChange={(e) => {
                    const value = e.currentTarget.value as DateFormat;
                    editField((f) => { f.$format = value; });
                  }}
                >
                  {DATE_FORMATS.map((format) => <option key={format} value={format}>{format}</option>)}
                </select>
              </div>
            }
            <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
              <span>Searchable</span>
              <input className="size-4 accent-blue-600" type="checkbox" checked={node.$searchable ?? true} onChange={(e) => {
                const v = e.currentTarget.checked;
                editField((f) => { f.$searchable = v; });
              }} />
            </label>
            <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
              <span>List</span>
              <input className="size-4 accent-blue-600" type="checkbox" checked={node.$list ?? true} onChange={(e) => {
                const v = e.currentTarget.checked;
                editField((f) => { f.$list = v; });
              }} />
            </label>
            <div className="flex items-start justify-between gap-3">
              <span className={labelClass}>Weight</span>
              <div className="space-y-2">
                <div className="flex items-center gap-2">
                  <label className="w-8 text-xs text-gray-500">Min</label>
                  <input className={`${inputClass} w-20`} type="number" min={0} max={node.$weight?.max ?? 100} value={node.$weight?.min ?? 0} onChange={(e) => {
                    const min = Number(e.currentTarget.value);
                    editField((f) => { f.$weight = { min, max: f.$weight?.max ?? 100 }; });
                  }} />
                </div>
                <div className="flex items-center gap-2">
                  <label className="w-8 text-xs text-gray-500">Max</label>
                  <input className={`${inputClass} w-20`} type="number" min={node.$weight?.min ?? 0} max={100} value={node.$weight?.max ?? 100} onChange={(e) => {
                    const max = Number(e.currentTarget.value);
                    editField((f) => { f.$weight = { max, min: f.$weight?.min ?? 0 }; });
                  }} />
                </div>
              </div>
            </div>
            <div className="flex items-center justify-between gap-3">
              <label className={labelClass}>Exact</label>
              <select
                className={`${inputClass} w-36`}
                value={node.$exact ?? ""}
                onChange={(e) => {
                  const v = EXACT_MODES.find((m) => m === e.currentTarget.value);
                  editField((f) => {
                    if (v) f.$exact = v;
                    else delete f.$exact;
                  });
                }}
              >
                <option value="">none</option>
                {EXACT_MODES.map((m) => <option key={m} value={m}>{m}</option>)}
              </select>
            </div>
            <div className="flex items-center justify-between gap-3">
              <label className={labelClass}>Analyzer</label>
              <select
                className={`${inputClass} w-36 max-w-full`}
                value={node.$analyzer ?? "$default"}
                onChange={(e) => {
                  const v = e.currentTarget.value;
                  editField((f) => { f.$analyzer = v; });
                }}
              >
                {analyzers.map((a) => <option key={a} value={a}>{a}</option>)}
              </select>
            </div>
            <label className="flex items-center justify-between gap-3 text-sm text-gray-700">
              <span>Vector</span>
              <input className="size-4 accent-blue-600" type="checkbox" checked={node.$vector ?? false} onChange={(e) => {
                const v = e.currentTarget.checked;
                editField((f) => { f.$vector = v; });
              }} />
            </label>
          </>
        )}

        {subfields && (
          <div className="space-y-3 border-l-2 border-gray-200 pl-3">
            <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
              {Object.entries(subfields).map(([sub, child]) => (
                <FieldCard key={sub} path={[...path, sub]} node={child} analyzers={analyzers} update={update} />
              ))}
            </div>
            {Object.keys(subfields).length === 0 && (
              <p className="text-xs text-gray-500">No sub-fields yet.</p>
            )}
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <input
                aria-label={`Add sub-field to ${path.join("/")}`}
                placeholder="sub-field name"
                value={newSub}
                onChange={(e) => { setNewSub(e.target.value); setSubError(null); }}
                onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); addSubfield(); } }}
                className={`${inputClass} min-w-0 flex-1`}
              />
              <KindSelect value={newSubKind} onChange={setNewSubKind} label={`Kind of new sub-field in ${path.join("/")}`} />
              <Button variant="secondary" size="sm" className="shrink-0" onClick={addSubfield} disabled={newSub.trim() === ""}>
                Add sub-field
              </Button>
            </div>
            {subError && <ErrorMessage error={subError} prefix="Couldn't add sub-field" />}
          </div>
        )}
      </div>
    </div>
  );
}