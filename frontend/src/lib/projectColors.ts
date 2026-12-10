import { PROJECT_COLORS, type ProjectColor } from "./types";

export interface ProjectColorSpec {
  label: string;
  dot: string;
  pill: string;
  swatch: string;
}

export const PROJECT_COLOR_SPECS: Record<ProjectColor, ProjectColorSpec> = {
  slate: {
    label: "Slate",
    dot: "bg-slate-400",
    pill: "border-slate-500/30 bg-slate-500/10 text-slate-200 hover:bg-slate-500/20",
    swatch: "bg-slate-400",
  },
  blue: {
    label: "Blue",
    dot: "bg-blue-400",
    pill: "border-blue-500/30 bg-blue-500/10 text-blue-200 hover:bg-blue-500/20",
    swatch: "bg-blue-400",
  },
  emerald: {
    label: "Emerald",
    dot: "bg-emerald-400",
    pill: "border-emerald-500/30 bg-emerald-500/10 text-emerald-200 hover:bg-emerald-500/20",
    swatch: "bg-emerald-400",
  },
  amber: {
    label: "Amber",
    dot: "bg-amber-400",
    pill: "border-amber-500/30 bg-amber-500/10 text-amber-200 hover:bg-amber-500/20",
    swatch: "bg-amber-400",
  },
  violet: {
    label: "Violet",
    dot: "bg-violet-400",
    pill: "border-violet-500/30 bg-violet-500/10 text-violet-200 hover:bg-violet-500/20",
    swatch: "bg-violet-400",
  },
  rose: {
    label: "Rose",
    dot: "bg-rose-400",
    pill: "border-rose-500/30 bg-rose-500/10 text-rose-200 hover:bg-rose-500/20",
    swatch: "bg-rose-400",
  },
  cyan: {
    label: "Cyan",
    dot: "bg-cyan-400",
    pill: "border-cyan-500/30 bg-cyan-500/10 text-cyan-200 hover:bg-cyan-500/20",
    swatch: "bg-cyan-400",
  },
};

export function isProjectColor(value: unknown): value is ProjectColor {
  return (
    typeof value === "string" &&
    (PROJECT_COLORS as readonly string[]).includes(value)
  );
}

export function projectColorSpec(
  color?: ProjectColor | null,
): ProjectColorSpec {
  return PROJECT_COLOR_SPECS[color ?? "slate"];
}
