import { useId, useState, type ReactNode } from "react";
import { useDatabaseConfig } from "../../hooks/useDatabases";
import type { DatabaseConfig, SyncMode, Time } from "../../types/database";
import Button from "../ui/Button";
import ErrorMessage from "../ui/ErrorMessage";
import SuccessMessage from "../ui/SuccessMessage";

const SYNC_MODES: readonly SyncMode[] = ["Manual", "SyncEach"];

type CascadeStep = keyof DatabaseConfig["search"]["cascade"];

const CASCADE_LABELS: Record<CascadeStep, string> = {
  name: "Name",
  exact: "Exact",
  phrase: "Phrase",
  fuzzy: "Fuzzy",
  all: "All words",
  all_but_one: "All but one",
  any: "Any word",
};

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

interface Props {
  configuration: DatabaseConfig;
  db: string;
}

export default function DBConfig({ configuration, db }: Props) {
  const { save, isSaving, saveError } = useDatabaseConfig(db);
  const [config, setConfig] = useState(configuration);
  const [justSaved, setJustSaved] = useState(false);

  const [prevConfiguration, setPrevConfiguration] = useState(configuration);
  if (configuration !== prevConfiguration) {
    setPrevConfiguration(configuration);
    if (same(config, prevConfiguration)) setConfig(configuration);
  }

  const dirty = !same(config, configuration);

  const update = (change: (draft: DatabaseConfig) => void) => {
    setJustSaved(false);
    setConfig((prev) => {
      const next = structuredClone(prev);
      change(next);
      return next;
    });
  };

  const cascadeValues = Object.values(config.search.cascade);
  const cascadeHasDuplicates = new Set(cascadeValues).size !== cascadeValues.length;

  const defaultConfig:DatabaseConfig={ 
    "enable_background_compaction": true,
    "dead_file_treshold": 0.5,
    "bootable": true,
    "sync_mode": "Manual",
    "skip_unreplayable_wal_records": false,
    "runtime": {
      "flush_threshold": 134217728,
      "indexing_batch_size": 100000,
      "compaction": {
        "max_segments_per_compaction": 16,
        "compact_when_segments_at_least": 2,
        "size_ratio": 2,
        "min_width": 4,
        "max_segments": 10,
        "idle_merge_after": {
          "secs": 10,
          "nanos": 0
        }
      }
    },
    "compaction_interval": {
      "secs": 30,
      "nanos": 0
    },
    "incremental_backup_interval": {
      "secs": 3600,
      "nanos": 0
    },
    "full_backup_interval":{
      "secs": 86400,
      "nanos": 0
    },
    "backup_lifetime": {
      "secs": 604800,
      "nanos": 0 },
      "embed": {
        "max_docs_per_round": 10000,
        "embed_batch": 1024,
        "wait_for_load": true,
        "round_time_budget": {
          "secs": 120,
          "nanos": 0
        }
      },
      "search": {
        "cascade": {
          "name": 1,
          "exact": 2,
          "phrase": 3,
          "fuzzy": 4,
          "all": 5,
          "all_but_one": 6,
          "any": 7
        }
      }
    };

  return (
    <form
      className="rounded-lg border border-gray-200 bg-white"
      onSubmit={(e) => {
        e.preventDefault();
        save(config, { onSuccess: () => setJustSaved(true) });
      }}
    >
      <header className="flex flex-wrap items-center justify-between gap-3 border-b border-gray-200 px-4 py-3">
        <div>
          <h2 className="text-sm font-semibold text-gray-900">Database configuration</h2>
          {dirty && <p className="text-xs text-amber-700">Unsaved changes</p>}
        </div>
        <div className="flex gap-2">
          {!same(config, defaultConfig)&& !same(defaultConfig, configuration) && (
          <Button onClick={() =>{ setConfig(defaultConfig)}} disabled={isSaving}>
            Reset to default configuration
          </Button>
          )}
          {dirty && (
            <Button onClick={() => setConfig(configuration)} disabled={isSaving}>
              Discard
            </Button>
          )}
          <Button type="submit" variant="primary" disabled={!dirty} loading={isSaving}>
            Save
          </Button>
        </div>
      </header>

      <div className="space-y-6 p-4">
        <ErrorMessage error={saveError} prefix="Couldn't save configuration" />
        {justSaved && !dirty && <SuccessMessage>Configuration saved.</SuccessMessage>}

        <Section title="General">
          <CheckboxField
            label="Background compaction"
            checked={config.enable_background_compaction}
            onChange={(v) => update((c) => void (c.enable_background_compaction = v))}
          />
          <CheckboxField label="Bootable" checked={config.bootable} onChange={(v) => update((c) => void (c.bootable = v))} />
          <NumberField
            label="Dead file threshold"
            hint="0 - 1"
            min={0}
            max={1}
            step={0.05}
            value={config.dead_file_treshold}
            onChange={(v) => update((c) => void (c.dead_file_treshold = v))}
          />
          <SelectField
            label="Sync mode"
            value={config.sync_mode}
            options={SYNC_MODES}
            onChange={(v) => update((c) => void (c.sync_mode = v))}
          />
          <CheckboxField
            label="Skip unreplayable wal records"
            checked={config.skip_unreplayable_wal_records}
            onChange={(v) => update((c) => void (c.skip_unreplayable_wal_records = v))}
          />
        </Section>

        <Section title="Runtime">
          <NumberField
            label="Flush threshold"
            suffix="MB"
            value={config.runtime.flush_threshold/1048576}
            onChange={(v) => update((c) => void (c.runtime.flush_threshold = v*1048576))}
          />
          <NumberField
            label="Indexing batch size"
            suffix="docs"
            min={1}
            value={config.runtime.indexing_batch_size}
            onChange={(v) => update((c) => void (c.runtime.indexing_batch_size = v))}
          />
        </Section>

        <Section title="Compaction">
          <NumberField
            label="Max segments per compaction"
            min={1}
            value={config.runtime.compaction.max_segments_per_compaction}
            onChange={(v) => update((c) => void (c.runtime.compaction.max_segments_per_compaction = v))}
          />
          <NumberField
            label="Compact when segments ≥"
            min={1}
            value={config.runtime.compaction.compact_when_segments_at_least}
            onChange={(v) => update((c) => void (c.runtime.compaction.compact_when_segments_at_least = v))}
          />
          <NumberField
            label="Size ratio"
            min={1}
            step="any"
            value={config.runtime.compaction.size_ratio}
            onChange={(v) => update((c) => void (c.runtime.compaction.size_ratio = v))}
          />
          <NumberField
            label="Min width"
            min={1}
            value={config.runtime.compaction.min_width}
            onChange={(v) => update((c) => void (c.runtime.compaction.min_width = v))}
          />
          <NumberField
            label="Max segments"
            min={1}
            value={config.runtime.compaction.max_segments}
            onChange={(v) => update((c) => void (c.runtime.compaction.max_segments = v))}
          />
          <DurationField
            label="Idle merge after"
            value={config.runtime.compaction.idle_merge_after}
            onChange={(v) => update((c) => void (c.runtime.compaction.idle_merge_after = v))}
          />
          <DurationField
            label="Compaction interval"
            value={config.compaction_interval}
            onChange={(v) => update((c) => void (c.compaction_interval = v))}
          />
        </Section>

        <Section title="Backups">
          <DurationField
            label="Incremental backup every"
            value={config.incremental_backup_interval}
            onChange={(v) => update((c) => void (c.incremental_backup_interval = v))}
          />
          <DurationField
            label="Full backup every"
            value={config.full_backup_interval}
            onChange={(v) => update((c) => void (c.full_backup_interval = v))}
          />
          <DurationField
            label="Keep backups for"
            value={config.backup_lifetime}
            onChange={(v) => update((c) => void (c.backup_lifetime = v))}
          />
        </Section>

        <Section title="Embedding">
          <NumberField
            label="Max docs per round"
            min={1}
            value={config.embed.max_docs_per_round}
            onChange={(v) => update((c) => void (c.embed.max_docs_per_round = v))}
          />
          <NumberField
            label="Embed batch"
            min={1}
            value={config.embed.embed_batch}
            onChange={(v) => update((c) => void (c.embed.embed_batch = v))}
          />
          <DurationField
            label="Round time budget"
            value={config.embed.round_time_budget}
            onChange={(v) => update((c) => void (c.embed.round_time_budget = v))}
          />
          <CheckboxField
            label="Wait for load"
            checked={config.embed.wait_for_load}
            onChange={(v) => update((c) => void (c.embed.wait_for_load = v))}
          />
        </Section>

          {/* velak mosh sitos partaisit kaa bidamus objektus kuriem mainit secibu un var kadu iznemt */}
        <Section title="Search cascade" description="The order in which match strategies are tried. Lower runs first.">
          {(Object.keys(CASCADE_LABELS) as CascadeStep[]).map((step) => (
            <NumberField
              key={step}
              label={CASCADE_LABELS[step]}
              min={1}
              value={config.search.cascade[step]}
              onChange={(v) => update((c) => void (c.search.cascade[step] = v))}
            />
          ))}
          {cascadeHasDuplicates && (
            <p className="text-xs text-amber-700 sm:col-span-2">Two or more steps share the same position.</p>
          )}
        </Section>
      </div>
    </form>
  );
}


const inputClass =
  "rounded-md border border-gray-300 bg-white px-2 py-1.5 text-sm outline-none focus:ring-2 focus:ring-blue-500 invalid:border-red-400";

function Section({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
  return (
    <fieldset>
      <legend className="text-xs font-semibold uppercase tracking-wide text-gray-500">{title}</legend>
      {description && <p className="mt-1 text-xs text-gray-500">{description}</p>}
      <div className="mt-2 grid gap-x-10 gap-y-1 sm:grid-cols-2">{children}</div>
    </fieldset>
  );
}

function Row({ id, label, hint, children }: { id: string; label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 border-b border-gray-100 py-1.5">
      <div className="min-w-0">
        <label htmlFor={id} className="block text-sm text-gray-700">
          {label}
        </label>
        {hint && <p className="text-xs text-gray-400">{hint}</p>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

function CheckboxField({ label, checked, onChange }: { label: string; checked: boolean; onChange: (v: boolean) => void }) {
  const id = useId();
  return (
    <Row id={id} label={label}>
      <input
        id={id}
        type="checkbox"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
        className="h-4 w-4 cursor-pointer accent-blue-600"
      />
    </Row>
  );
}

function SelectField<T extends string>({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: T;
  options: readonly T[];
  onChange: (v: T) => void;
}) {
  const id = useId();
  return (
    <Row id={id} label={label}>
      <select
        id={id}
        value={value}
        onChange={(e) => {
          const picked = options.find((o) => o === e.target.value);
          if (picked) onChange(picked);
        }}
        className={`${inputClass} w-40`}
      >
        {options.map((o) => (
          <option key={o} value={o}>
            {o}
          </option>
        ))}
      </select>
    </Row>
  );
}

interface NumberFieldProps {
  label: string;
  value: number;
  onChange: (v: number) => void;
  hint?: string;
  suffix?: string;
  min?: number;
  max?: number;
  step?: number | "any";
}

function NumberField({ label, value, onChange, hint, suffix, min = 0, max, step = 1 }: NumberFieldProps) {
  const id = useId();
  const [text, setText] = useState(String(value));

  const [prevValue, setPrevValue] = useState(value);
  if (value !== prevValue) {
    setPrevValue(value);
    if (Number(text) !== value) setText(String(value));
  }

  return (
    <Row id={id} label={label} hint={hint}>
      <div className="flex items-center gap-1.5">
        <input
          id={id}
          type="number"
          required 
          min={min}
          max={max}
          step={step}
          value={text}
          onChange={(e) => {
            setText(e.target.value);
            const n = e.target.valueAsNumber;
            if (!Number.isNaN(n)) onChange(n);
          }}
          className={`${inputClass} w-32 text-right tabular-nums`}
        />
        <span className="w-8 text-xs text-gray-400">{suffix}</span>
      </div>
    </Row>
  );
}

function DurationField({ label, value, onChange }: { label: string; value: Time; onChange: (v: Time) => void }) {
  return (
    <NumberField
      label={label}
      hint={formatDuration(value.secs)}
      suffix="s"
      value={value.secs}
      onChange={(secs) => onChange({ ...value, secs })} 
    />
  );
}

function formatDuration(totalSecs: number) {
  const parts: string[] = [];
  let s = Math.floor(totalSecs);
  for (const [unit, size] of [["d", 86400], ["h", 3600], ["m", 60]] as const) {
    if (s >= size) {
      parts.push(`${Math.floor(s / size)}${unit}`);
      s %= size;
    }
  }
  if (s > 0 || parts.length === 0) parts.push(`${s}s`);
  return parts.join(" ");
}
