import type { ApiResponse } from "./api"

export type listBackupwithStatusResponse = ApiResponse<{
    backups: [
      {
        backup_id: string;
        created_at: number;
        backup_type: "Full" | "Incremental";
        start_offset: number;
        document_count: number;
        record_count: number;
        parent_backup_id: null|string;
        last_backup_segment: number;
        last_backup_offset: number;
      }
    ]
}>;