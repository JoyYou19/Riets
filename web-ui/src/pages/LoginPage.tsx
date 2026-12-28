import { useState } from "react";
import { Navigate, useLocation } from "react-router";
import Button from "../components/ui/Button";
import ErrorMessage from "../components/ui/ErrorMessage";
import Input from "../components/ui/Input";
import { useAuth } from "../context/AuthContext";
import { useLogin } from "../hooks/useAuthApi";
import ThemeToggle from "../components/ui/ThemeToggle";

export default function LoginPage() {
  const { token } = useAuth();
  const location = useLocation();
  const login = useLogin();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");

  // RequireAuth put the page we were trying to open into location.state.
  const from = (location.state as { from?: { pathname: string } } | null)?.from?.pathname ?? "/databases";

  // After a successful login, useLogin stores the token → this component re-renders → we redirect.
  if (token) return <Navigate to={from} replace />;

  return (
    <div className="flex min-h-screen items-center justify-center bg-canvas px-4">
      <form
        className="w-full max-w-sm space-y-4 rounded-lg border border-line bg-surface p-6 "
        onSubmit={(e) => {
          e.preventDefault();
          login.mutate({ username, password });
        }}
      >
        <div>
          <div className="flex justify-between items-center">
            <h1 className="text-xl font-semibold tracking-tight text-fg">Corelamo</h1>
            <ThemeToggle/>
          </div>
          <p className="mt-1 text-sm text-muted">Sign in to manage your databases.</p>
        </div>
        <Input
          label="Username"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          autoComplete="username"
          autoFocus
        />
        <Input
          label="Password"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
        />
        <ErrorMessage error={login.error} />
        <Button
          type="submit"
          variant="primary"
          className="w-full"
          disabled={!username || !password}
          loading={login.isPending}
        >
          Sign in
        </Button>
      </form>
    </div>
  );
}
