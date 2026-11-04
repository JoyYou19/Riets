import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { setAuthToken, setUnauthorizedHandler } from "../api/client";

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
    setAuthToken(t); // set before the first request goes out
    return t;
  });

  const login = (t: string) => {
    localStorage.setItem("token", t);
    setAuthToken(t);
    setToken(t);
  };

  const logout = () => {
    localStorage.removeItem("token");
    setAuthToken(null);
    setToken(null);
  };

  // Any 401 from the API (expired token) logs the user out → RequireAuth redirects to /login.
  useEffect(() => {
    setUnauthorizedHandler(logout);
    return () => setUnauthorizedHandler(null);
  }, []);

  return <AuthContext.Provider value={{ token, login, logout }}>{children}</AuthContext.Provider>;
}

export function useAuth() {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error("useAuth must be used inside <AuthProvider>");
  return ctx;
}
