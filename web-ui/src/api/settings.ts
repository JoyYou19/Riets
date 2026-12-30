import { apiFetch } from "./client";
import type { ApiResponse, DefaultResponse, TimingsRequest } from "../types/api";
import type { EmbeddingModels, ServerSettings, SettingChanges } from "../types/settings";

export const getServerSettings = (signal?: AbortSignal) =>
  apiFetch<ApiResponse<ServerSettings>>("/api/settings", { signal });

export const changeServerSettings = (changes: SettingChanges) =>
  apiFetch<DefaultResponse>("/api/settings", { method: "POST", body: changes });

export const listModels = (signal?: AbortSignal) =>
  apiFetch<ApiResponse<EmbeddingModels>>("/api/list-models", { signal });

export const timings = (req?: TimingsRequest, signal?: AbortSignal) =>
  apiFetch<string>("/api/list-models", { signal, body:req, returnText:true});