import { apiFetch, seg } from "./client";
import type {
  CreateUserRequest,
  ListUsersResponse,
  UpdatePasswordRequest,
  UpdateRoleRequest,
} from "../types/auth";
import type { DefaultResponse } from "../types/api";

const userPath = (username: string) => `/api/users/${seg(username)}`;

export const listUsers = (signal?: AbortSignal) =>
  apiFetch<ListUsersResponse>("/api/users/list-users", { signal });

// NOTE: create-user path/method is a guess — adjust to the server.
export const createUser = (req: CreateUserRequest) =>
  apiFetch<DefaultResponse>("/api/users", { method: "POST", body: req });

export const deleteUser = (username: string) =>
  apiFetch<DefaultResponse>(userPath(username), { method: "DELETE" });

export const updatePassword = (username: string, req: UpdatePasswordRequest) =>
  apiFetch<DefaultResponse>(`${userPath(username)}/password`, { method: "PUT", body: req });

export const updateRoles = (username: string, req: UpdateRoleRequest) =>
  apiFetch<DefaultResponse>(`${userPath(username)}/roles`, { method: "PUT", body: req });
