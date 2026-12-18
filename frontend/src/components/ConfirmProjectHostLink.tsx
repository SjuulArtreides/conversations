import type { ProjectHostLinkRequired } from "@/lib/sharedProjects";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";

export function ConfirmProjectHostLink({
  link,
  saving,
  onCancel,
  onConfirm,
}: {
  link: ProjectHostLinkRequired;
  saving: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const audience =
    link.project.visibility === "organization"
      ? "Anyone signed in"
      : "Project members";
  return (
    <Dialog open onOpenChange={(open) => !open && !saving && onCancel()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Link {link.hostLabel} to {link.project.name}?</DialogTitle>
          <DialogDescription>
            {audience} can see the machine name and public identifier on the
            project page. The machine still controls access to session content.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="ghost" disabled={saving} onClick={onCancel}>
            Cancel
          </Button>
          <Button disabled={saving} onClick={onConfirm}>
            {saving ? "Moving…" : "Link and move session"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
