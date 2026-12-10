import { PROJECT_COLORS, type ProjectColor } from "./types";

export interface ProjectColorSpec {
  label: string;
  dot: string;
  pill: string;
  swatch: string;
  /** Subtle colored border for grouped tabs (left rail / bottom horizontal bar). */
  accentBorder: string;
  /** Compact Chrome-style pill for horizontal tab group headers. */
  groupPill: string;
}

export const PROJECT_COLOR_SPECS: Record<ProjectColor, ProjectColorSpec> = {
  slate: {
    label: "Slate",
    dot: "bg-slate-400",
    pill: "border-slate-500/30 bg-slate-500/10 text-slate-700 dark:text-slate-200 hover:bg-slate-500/20",
    swatch: "bg-slate-400",
    accentBorder: "border-slate-400/50",
    groupPill:
      "border-slate-500/35 bg-slate-500/15 text-slate-700 dark:text-slate-200 hover:bg-slate-500/25",
  },
  blue: {
    label: "Blue",
    dot: "bg-blue-400",
    pill: "border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-200 hover:bg-blue-500/20",
    swatch: "bg-blue-400",
    accentBorder: "border-blue-400/60",
    groupPill:
      "border-blue-500/35 bg-blue-500/15 text-blue-700 dark:text-blue-200 hover:bg-blue-500/25",
  },
  emerald: {
    label: "Emerald",
    dot: "bg-emerald-400",
    pill: "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-200 hover:bg-emerald-500/20",
    swatch: "bg-emerald-400",
    accentBorder: "border-emerald-400/60",
    groupPill:
      "border-emerald-500/35 bg-emerald-500/15 text-emerald-700 dark:text-emerald-200 hover:bg-emerald-500/25",
  },
  amber: {
    label: "Amber",
    dot: "bg-amber-400",
    pill: "border-amber-500/30 bg-amber-500/10 text-amber-800 dark:text-amber-200 hover:bg-amber-500/20",
    swatch: "bg-amber-400",
    accentBorder: "border-amber-400/60",
    groupPill:
      "border-amber-500/35 bg-amber-500/15 text-amber-800 dark:text-amber-200 hover:bg-amber-500/25",
  },
  violet: {
    label: "Violet",
    dot: "bg-violet-400",
    pill: "border-violet-500/30 bg-violet-500/10 text-violet-700 dark:text-violet-200 hover:bg-violet-500/20",
    swatch: "bg-violet-400",
    accentBorder: "border-violet-400/60",
    groupPill:
      "border-violet-500/35 bg-violet-500/15 text-violet-700 dark:text-violet-200 hover:bg-violet-500/25",
  },
  rose: {
    label: "Rose",
    dot: "bg-rose-400",
    pill: "border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-200 hover:bg-rose-500/20",
    swatch: "bg-rose-400",
    accentBorder: "border-rose-400/60",
    groupPill:
      "border-rose-500/35 bg-rose-500/15 text-rose-700 dark:text-rose-200 hover:bg-rose-500/25",
  },
  cyan: {
    label: "Cyan",
    dot: "bg-cyan-400",
    pill: "border-cyan-500/30 bg-cyan-500/10 text-cyan-800 dark:text-cyan-200 hover:bg-cyan-500/20",
    swatch: "bg-cyan-400",
    accentBorder: "border-cyan-400/60",
    groupPill:
      "border-cyan-500/35 bg-cyan-500/15 text-cyan-800 dark:text-cyan-200 hover:bg-cyan-500/25",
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
