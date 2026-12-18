import { hostControl } from "./hostControl";
import { HOST_SCOPE, type OperationName } from "./hostAuth";
import { checkBody, type ProjectPeerEntry } from "./privateChannel";
import type { Project, ProjectColor } from "./types";

const WRITE_OPS = new Set<OperationName>([
  "projects.create",
  "projects.update",
  "projects.delete",
  "session.project.set",
  "project.peer.add",
  "project.peer.remove",
]);

async function operation(
  hostId: string,
  op: OperationName,
  session: string,
  args: Record<string, unknown> = {},
) {
  const result = await hostControl.privateRead(
    hostId,
    (channel) => channel.operation(op, session, args),
    { allowUnlock: WRITE_OPS.has(op) },
  );
  if (result.status !== "executed" && result.status !== "replayed") {
    if (
      result.detail === "unknown operation" &&
      (op === "projects.update" || op === "projects.delete")
    ) {
      throw new Error(
        "Update Conversations on this host to edit or delete private projects.",
      );
    }
    if (
      result.detail?.startsWith("malformed operation: unknown field `color`")
    ) {
      throw new Error(
        "Update Conversations on this host to set project colors.",
      );
    }
    throw new Error(result.detail ?? "The host could not update projects.");
  }
  return result;
}

export interface PrivateProjectInput {
  id?: string;
  name: string;
  description?: string | null;
  color?: ProjectColor | null;
}

function parseProjectDetail(detail: string | null): Project {
  const body = checkBody({
    kind: "projects",
    projects: [JSON.parse(detail ?? "null")],
  });
  if (body?.kind !== "projects" || !body.projects[0]) {
    throw new Error("The host returned an unreadable project.");
  }
  return body.projects[0];
}

const hostsWithoutProjectColors = new Set<string>();

export function resetProjectListNegotiation(): void {
  hostsWithoutProjectColors.clear();
}

export const privateProjects = {
  async list(hostId: string): Promise<Project[]> {
    let colors = !hostsWithoutProjectColors.has(hostId);
    for (;;) {
      const result = await hostControl.privateRead(
        hostId,
        (channel) =>
          channel.operation(
            "projects.list",
            HOST_SCOPE,
            colors ? { colors: true } : {},
          ),
        { allowUnlock: false },
      );
      if (
        result.status === "refused" &&
        colors &&
        result.detail?.startsWith(
          "malformed operation: unknown field `colors`",
        )
      ) {
        hostsWithoutProjectColors.add(hostId);
        colors = false;
        continue;
      }
      if (result.status !== "executed" && result.status !== "replayed") {
        throw new Error(result.detail ?? "The host could not update projects.");
      }
      if (result.body?.kind !== "projects")
        throw new Error("The host returned unreadable projects.");
      return result.body.projects;
    }
  },
  async listShared(hostId: string): Promise<Project[]> {
    const result = await hostControl.privateRead(
      hostId,
      (channel) =>
        channel.operation("projects.shared.list", HOST_SCOPE, { colors: true }),
      { allowUnlock: false },
    );
    if (
      result.status === "refused" &&
      result.detail === "unknown operation"
    ) {
      return [];
    }
    if (result.status !== "executed" && result.status !== "replayed") {
      throw new Error(
        result.detail ?? "The host could not list shared projects.",
      );
    }
    if (result.body?.kind !== "projects")
      throw new Error("The host returned unreadable projects.");
    return result.body.projects;
  },
  async membership(hostId: string, session: string) {
    const result = await operation(hostId, "session.project.get", session, {
      session,
    });
    if (result.body?.kind !== "project_membership")
      throw new Error("The host returned unreadable project membership.");
    return { project_id: result.body.project_id };
  },
  async create(
    hostId: string,
    input: string | PrivateProjectInput,
  ): Promise<Project> {
    const payload = typeof input === "string" ? { name: input } : input;
    const args: Record<string, unknown> = {
      ...(payload.id ? { id: payload.id } : {}),
      name: payload.name,
      ...(payload.description ? { description: payload.description } : {}),
      ...(payload.color ? { color: payload.color } : {}),
    };
    const result = await operation(
      hostId,
      "projects.create",
      HOST_SCOPE,
      args,
    );
    return parseProjectDetail(result.detail);
  },
  async update(
    hostId: string,
    id: string,
    patch: PrivateProjectInput,
  ): Promise<Project> {
    const args: Record<string, unknown> = {
      id,
      name: patch.name,
      description: patch.description?.trim() ? patch.description.trim() : null,
      ...(patch.color ? { color: patch.color } : { color: null }),
    };
    const result = await operation(
      hostId,
      "projects.update",
      HOST_SCOPE,
      args,
    );
    return parseProjectDetail(result.detail);
  },
  async delete(hostId: string, id: string): Promise<void> {
    await operation(hostId, "projects.delete", HOST_SCOPE, { id });
  },
  async listPeers(
    hostId: string,
    projectId: string,
  ): Promise<{ agent_public_key: string | null; peers: ProjectPeerEntry[] }> {
    const result = await hostControl.privateRead(
      hostId,
      (channel) =>
        channel.operation("project.peer.list", HOST_SCOPE, {
          project_id: projectId,
        }),
      { allowUnlock: false },
    );
    if (
      result.status === "refused" &&
      result.detail === "unknown operation"
    ) {
      return { agent_public_key: null, peers: [] };
    }
    if (result.status !== "executed" && result.status !== "replayed") {
      throw new Error(
        result.detail ?? "The host could not list colleague project peers.",
      );
    }
    if (result.body?.kind !== "project_peers") {
      throw new Error("The host returned unreadable colleague project peers.");
    }
    return {
      agent_public_key: result.body.agent_public_key,
      peers: result.body.peers,
    };
  },
  async addPeer(
    hostId: string,
    projectId: string,
    descriptor: string,
    label: string,
  ): Promise<void> {
    await operation(hostId, "project.peer.add", HOST_SCOPE, {
      project_id: projectId,
      descriptor,
      label,
    });
  },
  async removePeer(
    hostId: string,
    projectId: string,
    peerHostId: string,
  ): Promise<void> {
    await operation(hostId, "project.peer.remove", HOST_SCOPE, {
      project_id: projectId,
      host_id: peerHostId,
    });
  },
  async assign(hostId: string, session: string, project_id: string | null) {
    const result = await operation(hostId, "session.project.set", session, {
      session,
      project_id,
    });
    const body = checkBody({
      kind: "project_membership",
      ...JSON.parse(result.detail ?? "null"),
    });
    if (body?.kind !== "project_membership")
      throw new Error("The host returned unreadable project membership.");
    return { project_id: body.project_id };
  },
};

// A colleague's host refuses the owner-only project list; it answers the guest-readable one.
export const projectListQuery = (
  hostId: string,
  guest: boolean,
): { queryKey: readonly string[]; queryFn: () => Promise<Project[]> } =>
  guest
    ? {
        queryKey: ["shared-host", hostId, "projects"],
        queryFn: () => privateProjects.listShared(hostId),
      }
    : {
        queryKey: ["private", hostId, "projects"],
        queryFn: () => privateProjects.list(hostId),
      };
