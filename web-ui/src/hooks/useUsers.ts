import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { createUser, deleteUser, listUsers, updatePassword, updateRoles } from "../api/users";
import type { Role } from "../types/auth";
import { keys } from "./queryKeys";

/** data is User[] (the envelope is unwrapped with `select`). */
export const useUsers = () =>
  useQuery({
    queryKey: keys.users,
    queryFn: ({ signal }) => listUsers(signal),
    select: (res) => res.data.users,
  });

/** Shared: after any user change, refetch the user list. */
function useInvalidateUsers() {
  const qc = useQueryClient();
  return () => qc.invalidateQueries({ queryKey: keys.users });
}

export function useCreateUser() {
  const invalidate = useInvalidateUsers();
  return useMutation({ mutationFn: createUser, onSuccess: invalidate });
}

/** deleteUser.mutate("ralfs") */
export function useDeleteUser() {
  const invalidate = useInvalidateUsers();
  return useMutation({ mutationFn: deleteUser, onSuccess: invalidate });
}

/** updatePassword.mutate({ username, password }) — list doesn't change, so no invalidation. */
export const useUpdatePassword = () =>
  useMutation({
    mutationFn: ({ username, password }: { username: string; password: string }) =>
      updatePassword(username, { password }),
  });

/** updateRoles.mutate({ username, roles: ["admin", "editor"] }) */
export function useUpdateRoles() {
  const invalidate = useInvalidateUsers();
  return useMutation({
    mutationFn: ({ username, roles }: { username: string; roles: Role[] }) =>
      updateRoles(username, { roles: roles }),
    onSuccess: invalidate,
  });
}
