import { useState, type KeyboardEvent } from "react";
import { useParams } from "react-router";
import Button from "../components/ui/Button";
import ErrorMessage from "../components/ui/ErrorMessage";
import Loading from "../components/ui/Loading";
import SuccessMessage from "../components/ui/SuccessMessage";
import { useDatabaseDict } from "../hooks/useDatabases";
import type { DatabaseDictionary} from "../types/dictionary";

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

function cleanDict(d: DatabaseDictionary): DatabaseDictionary {
  const clean = (groups: string[][]) =>
    groups.map((g) => [...new Set(g.map((w) => w.trim()).filter(Boolean))]).filter((g) => g.length >= 2);
  return { default: d.default, synonyms: { groups: clean(d.synonyms.groups) }, one_way: { groups: clean(d.one_way.groups) } };
}

export default function DatabaseDictionaryPage() {
  const { name = "" } = useParams();
  const { dictionary, isLoading, loadError } = useDatabaseDict(name);

  if (isLoading) return <Loading label="Loading dictionary…" />;
  if (loadError || !dictionary) return <ErrorMessage error={loadError} prefix="Couldn't load the dictionary" />;

  return <DictionaryEditor db={name} dictionary={dictionary} />;
}

type Phase = "idle" | "saving" | "reloading" | "applied";

function DictionaryEditor({ db, dictionary }: { db: string; dictionary: DatabaseDictionary }) {
  const { saveAsync, saveError, resetSaveError, reloadAsync, reloadError, resetReloadError } = useDatabaseDict(db);
  const [draft, setDraft] = useState(dictionary);
  const [phase, setPhase] = useState<Phase>("idle");
  const [needsReload, setNeedsReload] = useState(false);

  const [prev, setPrev] = useState(dictionary);
  if (dictionary !== prev) {
    setPrev(dictionary);
    if (same(draft, prev)) setDraft(dictionary);
  }

  const dirty = !same(cleanDict(draft), cleanDict(dictionary));
  const busy = phase === "saving" || phase === "reloading";

  const update = (change: (d: DatabaseDictionary) => void) => {
    setPhase("idle");
    setDraft((d) => {
      const next = structuredClone(d);
      change(next);
      return next;
    });
  };

  const saveAndApply = async () => {
    resetSaveError();
    resetReloadError();
    const cleaned = cleanDict(draft);
    try {
      setPhase("saving");
      await saveAsync(cleaned);
      setDraft(cleaned);
    } catch {
      setPhase("idle");
      return; // saveError shows the reason
    }
    await applyReload();
  };

  const applyReload = async () => {
    resetReloadError();
    try {
      setPhase("reloading");
      await reloadAsync();
      setNeedsReload(false);
      setPhase("applied");
    } catch {
      setNeedsReload(true); // reloadError shows the reason
      setPhase("idle");
    }
  };

  return (
    <form
      className="space-y-5"
      onSubmit={(e) => {
        e.preventDefault();
        if (dirty && !busy) saveAndApply();
      }}
    >
      {/* header */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <p className="max-w-prose text-sm text-gray-600">
          Words that should find each other in searches. Changes apply after saving and reloading the dictionary, which
          Save does for you.
        </p>
        <div className="flex gap-2">
          {dirty && (
            <Button onClick={() => setDraft(dictionary)} disabled={busy}>
              Discard
            </Button>
          )}
          <Button onClick={applyReload} loading={phase === "reloading" && !dirty} disabled={busy} title="Load the dictionary file into the database again">
            Reload
          </Button>
          <Button type="submit" variant="primary" disabled={!dirty} loading={busy && dirty}>
            {phase === "saving" ? "Saving…" : phase === "reloading" && dirty ? "Applying…" : "Save & apply"}
          </Button>
        </div>
      </div>

      <ErrorMessage error={saveError} prefix="Couldn't save" />
      {reloadError && (
        <div className="space-y-1">
          <ErrorMessage error={reloadError} prefix="Saved, but couldn't reload" />
          {needsReload && (
            <p className="text-xs text-amber-800">
              The new dictionary is saved but not in use yet. Press Reload to try again.
            </p>
          )}
        </div>
      )}
      {phase === "applied" && !dirty && <SuccessMessage>Dictionary saved and applied.</SuccessMessage>}
      {dirty && <p className="text-xs text-amber-700">Unsaved changes.</p>}

      {/* default */}
      <section className="rounded-lg border border-gray-200 bg-white p-4">
        <label className="flex items-start gap-3">
          <input
            type="checkbox"
            className="mt-0.5 size-4 accent-blue-600"
            checked={draft.default}
            onChange={(e) => update((d) => void (d.default = e.target.checked))}
          />
          <span>
            <span className="block text-sm font-medium text-gray-900">Use the built-in dictionary</span>
            <span className="block text-xs text-gray-500">
              Short forms, formulas and Roman numerals. Off: searches use only your groups below.
            </span>
          </span>
        </label>
      </section>

      <GroupSection
        title="Synonyms"
        hint="Every word in a group finds the others."
        example={["car", "automobile"]}
        groups={draft.synonyms.groups}
        oneWay={false}
        onChange={(groups) => update((d) => void (d.synonyms.groups = groups))}
      />

      <GroupSection
        title="One-way"
        hint="The first word also finds the others, but the others don't find it."
        example={["king", "monarch"]}
        groups={draft.one_way.groups}
        oneWay
        onChange={(groups) => update((d) => void (d.one_way.groups = groups))}
      />

      <p className="text-xs text-gray-500">
        A word with a capital letter only matches when typed exactly like that. Put <code>~</code> in front (
        <code>~NASA</code>) to match any case.
      </p>
    </form>
  );
}

function GroupSection({
  title,
  hint,
  example,
  groups,
  oneWay,
  onChange,
}: {
  title: string;
  hint: string;
  example: string[];
  groups: string[][];
  oneWay: boolean;
  onChange: (g: string[][]) => void;
}) {
  return (
    <section className="rounded-lg border border-gray-200 bg-white p-4">
      <h3 className="text-sm font-semibold text-gray-900">
        {title} <span className="font-normal text-gray-400">({groups.length})</span>
      </h3>
      <p className="mb-3 text-xs text-gray-500">{hint}</p>
      <div className="space-y-2">
        {groups.map((group, i) => (
          <div key={i} className="flex items-start gap-2">
            <WordChips
              words={group}
              oneWay={oneWay}
              placeholder={i === groups.length - 1 && group.length === 0 ? `e.g. ${example.join(", ")}` : "add word"}
              onChange={(words) => onChange(groups.map((g, j) => (j === i ? words : g)))}
            />
            <Button
              size="sm"
              variant="ghost"
              onClick={() => onChange(groups.filter((_, j) => j !== i))}
              aria-label={`Remove group ${i + 1}`}
              title="Remove group"
            >
              ✕
            </Button>
          </div>
        ))}
        {groups.length === 0 && <p className="text-xs text-gray-500">No groups yet.</p>}
        <Button size="sm" variant="ghost" className="text-blue-700" onClick={() => onChange([...groups, []])}>
          + Add group
        </Button>
      </div>
    </section>
  );
}


function WordChips({
  words,
  oneWay,
  placeholder,
  onChange,
}: {
  words: string[];
  oneWay: boolean;
  placeholder: string;
  onChange: (w: string[]) => void;
}) {
  const [text, setText] = useState("");

  const add = (raw: string) => {
    const parts = raw
      .split(",")
      .map((w) => w.trim())
      .filter((w) => w && !words.includes(w));
    if (parts.length) onChange([...words, ...parts]);
    setText("");
  };

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter" || e.key === ",") {
      e.preventDefault(); // don't submit the form / type the comma
      add(text);
    } else if (e.key === "Backspace" && text === "" && words.length) {
      onChange(words.slice(0, -1));
    }
  };

  const tooFew = words.length === 1;

  return (
    <div className="min-w-0 flex-1">
      <div className="flex min-h-9 flex-wrap items-center gap-1.5 rounded-md border border-gray-300 bg-white px-2 py-1 focus-within:ring-2 focus-within:ring-blue-500">
        {words.map((w, i) => (
          <span key={w} className="flex items-center gap-1">
            {oneWay && i === 1 && <span className="text-xs text-gray-400" aria-hidden>→</span>}
            <span
              className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-xs ${
                oneWay && i === 0 ? "bg-blue-100 text-blue-800" : "bg-gray-100 text-gray-700"
              }`}
              title={oneWay && i === 0 ? "Finds the words after the arrow" : undefined}
            >
              {w}
              <button
                type="button"
                onClick={() => onChange(words.filter((x) => x !== w))}
                className="cursor-pointer text-gray-400 hover:text-gray-700"
                aria-label={`Remove ${w}`}
              >
                ×
              </button>
            </span>
          </span>
        ))}
        <input
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={onKeyDown}
          onBlur={() => text.trim() && add(text)}
          onPaste={(e) => {
            const pasted = e.clipboardData.getData("text");
            if (pasted.includes(",")) {
              e.preventDefault();
              add(text + pasted);
            }
          }}
          placeholder={words.length === 0 ? placeholder : "add word"}
          aria-label="Add word"
          className="min-w-24 flex-1 border-0 bg-transparent py-0.5 font-mono text-xs outline-none"
        />
      </div>
      {tooFew && <p className="mt-0.5 text-xs text-amber-700">Add at least one more word, or the group does nothing.</p>}
    </div>
  );
}