import { useId, useState } from "react";
import PageHeader from "../components/layout/PageHeader";
import Button from "../components/ui/Button";
import ConfirmDialog from "../components/ui/ConfirmDialog";
import ErrorMessage from "../components/ui/ErrorMessage";
import Input from "../components/ui/Input";
import Loading from "../components/ui/Loading";
import Panel from "../components/ui/Panel";
import SuccessMessage from "../components/ui/SuccessMessage";
import { useChangeServerSettings, useModels, useServerSettings } from "../hooks/useSettings";
import type { ServerSetting, ServerSettings, SettingChanges } from "../types/settings";

interface Field {
  key: string;
  label: string;
  hint?: string;
  kind: "text" | "number" | "yes-no" | "choice";
  choices?: string[];
}

const SECTIONS: { title: string; fields: Field[] }[] = [
  {
    title: "Server",
    fields: [
      { key: "name", label: "Name", kind: "text" },
      {
        key: "host",
        label: "Who can connect",
        hint: "127.0.0.1: only this computer. 0.0.0.0: other computers too.",
        kind: "text",
      },
      { key: "port", label: "Port", hint: "For the API and this interface.", kind: "number" },
      { key: "trusted-proxies", label: "Proxy IP addresses", hint: "Separated by commas.", kind: "text" },
      { key: "auth", label: "Require login", kind: "yes-no" },
      { key: "web-interface", label: "Web interface", kind: "yes-no" },
      { key: "root-path", label: "Data folder", kind: "text" },
    ],
  },
  {
    title: "Requests",
    fields: [
      { key: "max_payload_size", label: "Largest request (MB)", kind: "number" },
      { key: "max_request_timeout", label: "Longest request (seconds)", kind: "number" },
      { key: "pretty", label: "Easy to read JSON answers", kind: "yes-no" },
    ],
  },
  {
    title: "Semantic search",
    fields: [
      { key: "embedding-model", label: "Embedding model", kind: "choice" },
      {
        key: "embedding-device",
        label: "Run the model on",
        kind: "choice",
        choices: ["auto", "cpu", "metal", "cuda"],
      },
      {
        key: "embedding-instances",
        label: "Copies of the model",
        hint: "Each one uses its full memory.",
        kind: "number",
      },
      { key: "embedding-batch-size", label: "Texts per model run", kind: "number" },
      { key: "embedding-max-tokens", label: "Tokens read per text", kind: "number" },
      {
        key: "embedding-max-chars",
        label: "Characters read per text",
        hint: "At least 4 per token.",
        kind: "number",
      },
    ],
  },
];

/** What the person should know before saving. */
function warningsFor(changes: SettingChanges): string[] {
  const warnings: string[] = [];
  if ("embedding-model" in changes || "embedding-max-tokens" in changes) {
    warnings.push("All documents with vector fields will be embedded again. This can take a long time.");
  }
  if ("host" in changes || "port" in changes) {
    warnings.push("This page will move to another address, and you may not reach it from this computer.");
  }
  if (changes["web-interface"] === "false") {
    warnings.push("This interface will be off. You can only turn it on again on the server.");
  }
  return warnings;
}

export default function CorelamoConfigPage() {
  const settings = useServerSettings();

  return (
    <div className="px-4 py-6 sm:px-8">
      <PageHeader title="Configuration" description="Settings of this server. Changes apply after a restart." />
      {settings.isPending ? (
        <Loading />
      ) : settings.isError ? (
        <ErrorMessage error={settings.error} prefix="Couldn't load the settings" />
      ) : (
        <SettingsForm current={settings.data} />
      )}
    </div>
  );
}

function SettingsForm({ current }: { current: ServerSettings }) {
  const models = useModels();
  const changeSettings = useChangeServerSettings();
  const [edited, setEdited] = useState<SettingChanges>({});
  const [confirming, setConfirming] = useState(false);

  const settingByKey = new Map(current.settings.map((setting) => [setting.key, setting]));
  // someone may type a value and then type the old one back: that is no change
  const changes: SettingChanges = Object.fromEntries(
    Object.entries(edited).filter(([key, value]) => settingByKey.get(key)?.saved !== value),
  );
  const hasChanges = Object.keys(changes).length > 0;
  const warnings = warningsFor(changes);

  const save = () =>
    changeSettings.mutate(changes, {
      onSuccess: () => setEdited({}),
      onSettled: () => setConfirming(false),
    });

  return (
    <>
      <form
        className="space-y-6"
        onSubmit={(event) => {
          event.preventDefault();
          if (!hasChanges) return;
          if (warnings.length > 0) setConfirming(true);
          else save();
        }}
      >
        {current.restart_needed && (
          <div
            role="status"
            className="rounded-md border border-warning-line bg-warning-soft px-3 py-2 text-sm text-warning-fg"
          >
            Some saved settings are not in use yet. Restart Corelamo to use them.
          </div>
        )}

        {SECTIONS.map((section) => (
          <Panel key={section.title} title={section.title}>
            <div className="grid gap-4 sm:grid-cols-2">
              {section.fields.map((field) => {
                const setting = settingByKey.get(field.key);
                if (!setting) return null;
                const choices =
                  field.key === "embedding-model" ? models.data?.map((model) => model.id) : field.choices;
                return (
                  <SettingField
                    key={field.key}
                    field={{ ...field, choices }}
                    setting={setting}
                    editedValue={edited[field.key]}
                    onChange={(value) => {
                      changeSettings.reset();
                      setEdited((previous) => ({ ...previous, [field.key]: value }));
                    }}
                  />
                );
              })}
            </div>
          </Panel>
        ))}

        <ErrorMessage error={changeSettings.error} prefix="Couldn't save" />
        {changeSettings.isSuccess && <SuccessMessage>Settings saved.</SuccessMessage>}

        <div className="flex justify-end gap-2">
          <Button disabled={!hasChanges} onClick={() => setEdited({})}>
            Undo changes
          </Button>
          <Button type="submit" variant="primary" disabled={!hasChanges} loading={changeSettings.isPending}>
            Save
          </Button>
        </div>
      </form>

      {/* outside the form: the dialog is a form too, and its submit would also submit this one */}
      {confirming && (
        <ConfirmDialog
          title="Save these settings?"
          message={
            <ul className="list-disc space-y-1 pl-4">
              {warnings.map((warning) => (
                <li key={warning}>{warning}</li>
              ))}
            </ul>
          }
          confirmLabel="Save"
          loading={changeSettings.isPending}
          onClose={() => setConfirming(false)}
          onConfirm={save}
        />
      )}
    </>
  );
}

interface SettingFieldProps {
  field: Field;
  setting: ServerSetting;
  editedValue: string | undefined;
  onChange: (value: string) => void;
}

function SettingField({ field, setting, editedValue, onChange }: SettingFieldProps) {
  const id = useId();
  const isLocked = setting.locked !== null;
  // a locked setting shows what the server really uses
  const value = isLocked ? setting.running : (editedValue ?? setting.saved);
  const waitsForRestart = !isLocked && setting.saved !== setting.running;
  const hint = isLocked
    ? `Locked: ${setting.locked}`
    : waitsForRestart
      ? `In use until the restart: ${setting.running || "(empty)"}`
      : field.hint;

  if (field.kind === "text" || field.kind === "number") {
    return (
      <Input
        label={field.label}
        hint={hint}
        type={field.kind}
        value={value}
        disabled={isLocked}
        onChange={(event) => onChange(event.target.value)}
      />
    );
  }

  const choices = field.kind === "yes-no" ? ["true", "false"] : (field.choices ?? []);
  // keeps a value that isn't in the list, such as cuda:1
  const allChoices = choices.includes(value) ? choices : [value, ...choices];
  const labelFor = (choice: string) =>
    field.kind === "yes-no" ? (choice === "true" ? "Yes" : "No") : choice;

  return (
    <div className="space-y-1">
      <label htmlFor={id} className="block text-sm font-medium text-fg-soft">
        {field.label}
      </label>
      <select
        id={id}
        value={value}
        disabled={isLocked}
        onChange={(event) => onChange(event.target.value)}
        className="w-full rounded-md border border-line-strong bg-surface px-3 py-1.5 text-sm outline-none focus:ring-2 focus:ring-accent"
      >
        {allChoices.map((choice) => (
          <option key={choice} value={choice}>
            {labelFor(choice)}
          </option>
        ))}
      </select>
      {hint && <p className="text-xs text-muted">{hint}</p>}
    </div>
  );
}