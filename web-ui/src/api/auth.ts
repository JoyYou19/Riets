import { apiFetch } from "./client";
import type { LoginRequest, LoginResponse } from "../types/auth";

export const login = (req: LoginRequest) =>
  apiFetch<LoginResponse>("/api/login", { method: "POST", body: req });
