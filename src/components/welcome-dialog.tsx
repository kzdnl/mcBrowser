import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

export function WelcomeDialog({
  isOpen,
  onComplete,
}: {
  isOpen: boolean;
  onComplete: () => void;
}) {
  const { t } = useTranslation();
  const start = useRef<HTMLButtonElement>(null);

  return (
    <Dialog
      open={isOpen}
      onOpenChange={(open) => {
        if (!open) onComplete();
      }}
    >
      <DialogContent
        data-slot="welcome-dialog"
        className="sm:max-w-md"
        onOpenAutoFocus={(event) => {
          event.preventDefault();
          start.current?.focus();
        }}
      >
        <DialogHeader>
          <DialogTitle>{t("welcome.title")}</DialogTitle>
          <DialogDescription>{t("account.local.guestHint")}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button ref={start} onClick={onComplete}>
            {t("welcome.next")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
