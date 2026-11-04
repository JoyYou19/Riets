import type { DefaultResponse } from "./api"

export interface SearchRequest{//api/databases/{db_name}/search
    docs: number,
    query: string,
    sort:{
        mode:string,
        fields?:Record<string,{ratio?:number;order?:"asc"|"desc"}>
    }
}
export interface SearchResponse extends DefaultResponse{
    data: Record<string, unknown>[],
}