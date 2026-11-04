import type { ApiResponse } from "./api"
export const ROLES =["admin", "viewer", "architect", "editor"] as const;
export type Role = (typeof ROLES)[number];

export interface CreateUserRequest{
    username: string,
    password: string,
    roles: Role[],
}
export interface DeleteUserRequest{ // api/users/{username}
    username: string,
}
export interface UpdatePasswordRequest{// api/users/{username}/password
    password:string,
}
export interface UpdateRoleRequest{// api/users/{username}/roles
    roles:Role[],
}
export type ListUsersResponse=ApiResponse<{ // api/users/list-users
    users: User[],
}>;

export interface User{
    username: string,
    roles: Role[],
}
export interface LoginRequest{
    username: string,
    password: string,
}
export type LoginResponse= ApiResponse<{
    token: string,
}>