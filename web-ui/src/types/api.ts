//Response for:
//update role/pwd, delete/create user
// create/delete/start/stop/restart/reindex/clear database
// set policy/config
export interface DefaultResponse{
    status: number,
    title: string,
    instance: string,
    request_id: string,
    time_taken: string,
}
export interface ApiResponse<T> extends DefaultResponse{
    data:T;
}