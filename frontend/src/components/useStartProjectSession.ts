import { useState } from "react";
import { useNavigate, useSearchParams } from "react-router-dom";
import { useQueryClient } from "@tanstack/react-query";
import { hostControl } from "@/lib/hostControl";
import { privateProjects } from "@/lib/privateProjects";
import { defaultSettingsQuery, waitForLive } from "./HostActions";
import { useToast } from "./ui/toast";

export function useStartProjectSession() {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const { toast } = useToast();
  const [busy, setBusy] = useState(false);

  async function start(hostId: string, projectId: string) {
    if (!hostId || busy) return;
    setBusy(true);
    try {
      const settings = await queryClient.fetchQuery(defaultSettingsQuery());
      const { sessionId } = await hostControl.startSession(
        settings.default_agent ?? "claude",
        undefined,
        hostId,
      );
      const fresh = await waitForLive(
        queryClient,
        hostId,
        (candidate) => candidate === sessionId,
      );
      try {
        await privateProjects.assign(hostId, sessionId, projectId);
        await queryClient.invalidateQueries({ queryKey: ["private", hostId] });
      } catch (error) {
        toast(
          `Session started, but could not assign to project: ${(error as Error).message}`,
          "error",
        );
      }
      if (fresh) {
        const params = new URLSearchParams({ host: hostId });
        if (searchParams.get("fullscreen") === "1") params.set("fullscreen", "1");
        navigate(`/private/${encodeURIComponent(fresh)}?${params}`, {
          state: { fitNewSession: fresh },
        });
      } else {
        toast("New session requested on your host.", "default");
      }
    } catch (error) {
      toast((error as Error).message || "Could not start session.", "error");
    } finally {
      setBusy(false);
    }
  }

  return { start, busy };
}
