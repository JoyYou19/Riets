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