import { apiFetch, seg } from "./client";
import type { ListBackupsResponse, GetLogsRequest } from "../types/backup";
import type { DefaultResponse } from "../types/api";

const dbPath = (name: string) => `/api/databases/${seg(name)}` 

export const listBackups = (name: string, signal?: AbortSignal) =>
    apiFetch<ListBackupsResponse>(`${dbPath(name)}/list-backups`, { signal });

export const restoreBackup = (name: string, backup_id: string) =>
    apiFetch<DefaultResponse>(`${dbPath(name)}/restore-backup/${seg(backup_id)}`, { method:"POST"});

export const deleteBackup = (name: string, backup_id: string) =>
    apiFetch<DefaultResponse>(`${dbPath(name)}/delete-backup/${seg(backup_id)}`, { method:"DELETE" });

export const backup = (name: string,) =>
    apiFetch<DefaultResponse>(`${dbPath(name)}/backup`, { method:"POST"});

export const backupIncremental = (name: string) =>
    apiFetch<DefaultResponse>(`${dbPath(name)}/backup/incremental`, { method:"POST" });

export const getLogs = (name: string,req?: GetLogsRequest, signal?: AbortSignal) =>
    apiFetch<string>(`${dbPath(name)}/get-logs`, { signal, body:req, returnText:true });

export const clearLogs = (name: string) =>
    apiFetch<DefaultResponse>(`${dbPath(name)}/clear-logs`, { method:"DELETE" });