export interface ServerSetting {
  key: string;
  /** In the settings file: used after the next start. */
  saved: string;
  /** Used right now. */
  running: string;
  default: string;
  /** Why it can't be changed here; null when it can. */
  locked: string | null;
}

export interface ServerSettings {
  settings: ServerSetting[];
  restart_needed: boolean;
}

/** Only the settings that change, by key. */
export type SettingChanges = Record<string, string>;

export interface EmbeddingModel {
  id: string;
  dims: number;
  default: boolean;
  loaded: boolean;
}

export interface EmbeddingModels {
  models: EmbeddingModel[];
}