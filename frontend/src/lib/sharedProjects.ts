import { api, ApiError } from "./api";
import type { VerifiablePairedHost } from "./hostPairing";
import { DESCRIPTOR_PREFIX } from "./hostStatements";
import { privateProjects } from "./privateProjects";
import type { Project } from "./types";

export function projectHostLabel(host: VerifiablePairedHost): string {
  return Array.from(host.label.trim()).slice(0, 64).join("") || "My machine";
}

/** Use the existing restricted project and signed origin-host claim. */
export async function makeProjectShared(
  project: Project,
  origin: VerifiablePairedHost,
  email: string,
): Promise<Project> {
  const claim = await privateProjects.shareClaim(origin.id, project.id, email);
  try {
    return await api.createSharedProject(
      project.name,
      project.description ?? undefined,
      project.color ?? null,
      claim,
      projectHostLabel(origin),
    );
  } catch (error) {
    if (error instanceof ApiError && error.status !== 409) throw error;
    // A retry after a lost reply can use the project already created by this account.
    const detail = await api.getProject(project.id).catch(() => null);
    if (
      detail?.project.owner_email?.toLowerCase() === email.toLowerCase() &&
      detail.hosts?.some(
        (row) =>
          row.host_id === origin.id &&
          row.owner_email.toLowerCase() === email.toLowerCase(),
      )
    ) {
      return detail.project;
    }
    throw error;
  }
}

export class ProjectHostLinkRequired extends Error {
  constructor(
    readonly project: Project,
    readonly hostLabel: string,
  ) {
    super("Confirm linking the machine to this project.");
  }
}

/** Prepare the project on a paired host before changing any session membership. */
export async function ensureSharedProjectOnHost(
  projectId: string,
  host: VerifiablePairedHost,
  email: string,
  approvedVisibility?: NonNullable<Project["visibility"]>,
): Promise<void> {
  const { project, hosts } = await api.getProject(projectId);
  const linked = hosts?.find((row) => row.host_id === host.id);
  if (linked && linked.owner_email.toLowerCase() !== email.toLowerCase()) {
    throw new Error("This machine is linked to the project by another member.");
  }
  const existing = (await privateProjects.list(host.id)).some(
    (local) => local.id === projectId,
  );
  if (!linked && existing) {
    throw new Error(
      "Link the existing project on this machine from the project page first.",
    );
  }
  // Link first so a failed host write leaves a setup that can safely be retried.
  if (!linked) {
    if (approvedVisibility !== (project.visibility ?? "restricted")) {
      throw new ProjectHostLinkRequired(project, projectHostLabel(host));
    }
    await api.linkProjectHost(
      projectId,
      `${DESCRIPTOR_PREFIX}${host.key}`,
      projectHostLabel(host),
    );
  }
  if (!existing) {
    try {
      await privateProjects.create(host.id, {
        id: projectId,
        name: project.name,
        description: project.description,
        color: project.color ?? null,
      });
    } catch (error) {
      // A concurrent assignment or a lost reply may have created it already.
      const projects = await privateProjects.list(host.id).catch(() => []);
      if (!projects.some((local) => local.id === projectId)) {
        throw new Error(
          `${projectHostLabel(host)} is linked. Retry the move to finish setup. ${(error as Error).message}`,
          { cause: error },
        );
      }
    }
  }
}
