import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { changeServerSettings, getServerSettings, listModels, timings } from "../api/settings";
import { keys } from "./queryKeys";
import type { TimingsRequest } from "../types/api";

export const useServerSettings = () =>
  useQuery({
    queryKey: keys.serverSettings,
    queryFn: ({ signal }) => getServerSettings(signal),
    select: (response) => response.data,
  });

export const useModels = () =>
  useQuery({
    queryKey: keys.models,
    queryFn: ({ signal }) => listModels(signal),
    select: (response) => response.data.models,
  });

/** changeSettings.mutate({ port: "7000" }) */
export function useChangeServerSettings() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: changeServerSettings,
    // returned, so the mutation ends only when the new values are here
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keys.serverSettings }),
  });
}

export function useTimings(req?: TimingsRequest){
  useQuery({
    queryKey: keys.timings,
    queryFn: ({ signal }) => timings(req, signal),
  });
}