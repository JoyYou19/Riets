import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";
import { setAuthToken, setUnauthorizedHandler } from "../api/client";
import { useQueryClient } from "@tanstack/react-query";

interface AuthState {
  token: string | null;
  login: (token: string) => void;
  logout: () => void;
}

const AuthContext = createContext<AuthState | null>(null);

const readStoredToken = () => {
  try {
    return localStorage.getItem("token");
  } catch {
    return null;
  }
};

export function AuthProvider({ children }: { children: ReactNode }) {
  const [token, setToken] = useState<string | null>(() => {
    const t = readStoredToken();
    setAuthToken(t);
    return t;
  });

  const login = (t: string) => {
    localStorage.setItem("token", t);
    setAuthToken(t);
    setToken(t);
  };

  const qc = useQueryClient();
  const logout = useCallback(() => {
    localStorage.removeItem("token");
    setAuthToken(null);
    setToken(null);
    qc.clear();
  }, [qc]);

  useEffect(() => {
    setUnauthorizedHandler(logout);
    return () => setUnauthorizedHandler(null);
  }, [logout]);

  return <AuthContext.Provider value={{ token, login, logout }}>{children}</AuthContext.Provider>;
}

export function useAuth() {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error("useAuth must be used inside <AuthProvider>");
  return ctx;
}
