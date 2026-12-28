import { useMutation, useQueryClient } from "@tanstack/react-query";
import { login as loginRequest } from "../api/auth";
import { useAuth } from "../context/AuthContext";

/** const login = useLogin(); login.mutate({ username, password }) */
export function useLogin() {
  const { login } = useAuth();
  return useMutation({
    mutationFn: loginRequest,
    onSuccess: (res) => login(res.data.token),
  });
}

/** Logs out and drops all cached data so the next user doesn't see it. */
export function useLogout() {
  const { logout } = useAuth();
  const qc = useQueryClient();
  return () => {
    logout();
    qc.clear();
  };
}
