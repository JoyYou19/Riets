import type { ApiResponse } from "./api"

export type ListBackupsResponse = ApiResponse<{
  backups: Backup[]
}>;

export interface GetLogsRequest{
  date?:string;
}

export type BackupType = "Full" | "Incremental";

export interface Backup {
  backup_id: string;
  created_at: number;
  backup_type: BackupType;
  start_offset: number;
  document_count: number;
  record_count: number;
  parent_backup_id: string | null;
  last_backup_segment: number;
  last_backup_offset: number;
}
