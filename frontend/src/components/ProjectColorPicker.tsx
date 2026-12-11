import { PROJECT_COLORS, type ProjectColor } from "@/lib/types";
import { PROJECT_COLOR_SPECS, projectColorSpec } from "@/lib/projectColors";
import { cn } from "@/lib/utils";

export function ProjectDot({
  color,
  className,
}: {
  color?: ProjectColor | null;
  className?: string;
}) {
  const spec = projectColorSpec(color);
  return (
    <span
      aria-hidden
      className={cn("inline-block size-2.5 shrink-0 rounded-full", spec.dot, className)}
    />
  );
}

export function ProjectColorPicker({
  value,
  onChange,
  disabled,
}: {
  value: ProjectColor | null;
  onChange: (next: ProjectColor | null) => void;
  disabled?: boolean;
}) {
  return (
    <div
      className="flex flex-wrap items-center gap-1.5"
      role="group"
      aria-label="Project color"
    >
      <span className="mr-1 text-xs text-muted-foreground">Color</span>
      <button
        type="button"
        disabled={disabled}
        aria-label="Default color"
        aria-pressed={value === null}
        title="Default color"
        onClick={() => onChange(null)}
        className={cn(
          "flex h-6 items-center rounded-full border px-2 text-xs transition-colors disabled:opacity-50",
          value === null
            ? "border-foreground/60 bg-accent text-foreground"
            : "border-border text-muted-foreground hover:bg-accent hover:text-foreground",
        )}
      >
        None
      </button>
      {PROJECT_COLORS.map((token) => {
        const spec = PROJECT_COLOR_SPECS[token];
        const selected = value === token;
        return (
          <button
            key={token}
            type="button"
            disabled={disabled}
            aria-label={`${spec.label} color`}
            aria-pressed={selected}
            title={spec.label}
            onClick={() => onChange(token)}
            className={cn(
              "flex size-6 items-center justify-center rounded-full border transition-all disabled:opacity-50",
              selected
                ? "border-foreground ring-2 ring-ring ring-offset-1 ring-offset-background"
                : "border-transparent hover:border-border",
            )}
          >
            <span className={cn("size-3.5 rounded-full", spec.swatch)} />
          </button>
        );
      })}
    </div>
  );
}
