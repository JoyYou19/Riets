export interface DefaultResponse{
    status: number,
    title: string,
    instance: string,
    request_id: string,
    time_taken_ms: number,
}
export interface ApiResponse<T> extends DefaultResponse{
    data:T;
}

export type ListModelsResponse = ApiResponse<{
    models: Model[]
}>;

export interface Model{
    id: string,
    dims: number,
    default: boolean,
    loaded: boolean
}

export const TIMING_CATEGORIES = ["search", "inserting", "retrieve_opps", "modifying_documents", "database_lifecycle", "reindex", "backup", "restore", "disk_usage", "command_parsing"] as const;
export type TimingCategories = (typeof TIMING_CATEGORIES)[number];

export interface TimingsRequest{//sis request ir optional
    categories: TimingCategories[],
    file: string
}