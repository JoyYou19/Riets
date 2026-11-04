import { apiFetch } from "./client";
import type { LoginRequest, LoginResponse } from "../types/auth";

// NOTE: login path isn't in the types file — change it to the real endpoint.
export const login = (req: LoginRequest) =>
  apiFetch<LoginResponse>("/api/login", { method: "POST", body: req });
