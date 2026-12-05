import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { LoadingButton } from "@/components/loading-button";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useCloudAuth } from "@/hooks/use-cloud-auth";
import { translateBackendError } from "@/lib/backend-errors";
import { showErrorToast, showSuccessToast } from "@/lib/toast-utils";

interface DeviceCodeVerifyDialogProps {
  isOpen: boolean;
  onClose: (loginOccurred?: boolean) => void;
}

export function DeviceCodeVerifyDialog({
  isOpen,
  onClose,
}: DeviceCodeVerifyDialogProps) {
  const { t } = useTranslation();
  const { exchangeDeviceCode } = useCloudAuth();
  const [linkCode, setLinkCode] = useState("");
  const [isVerifying, setIsVerifying] = useState(false);
  const [email, setEmail] = useState("");
  const [challengeId, setChallengeId] = useState("");
  const [sending, setSending] = useState(false);

  const requestCode = async () => {
    setSending(true);
    try {
      setChallengeId(
        await invoke<string>("cloud_request_email_code", {
          email: email.trim(),
        }),
      );
      setLinkCode("");
    } catch (error) {
      showErrorToast(translateBackendError(t, error));
    } finally {
      setSending(false);
    }
  };

  useEffect(() => {
    if (isOpen) {
      setEmail("");
      setLinkCode("");
      setChallengeId("");
    }
  }, [isOpen]);

  const handleVerify = async () => {
    const trimmed = linkCode.trim();
    if (!trimmed) return;
    setIsVerifying(true);
    try {
      await exchangeDeviceCode(challengeId, trimmed);
      showSuccessToast(t("sync.cloud.loginSuccess"));
      try {
        await invoke("restart_sync_service");
      } catch (e) {
        console.error("Failed to restart sync service:", e);
      }
      onClose(true);
    } catch (error) {
      console.error("Device-code exchange failed:", error);
      showErrorToast(translateBackendError(t, error));
    } finally {
      setIsVerifying(false);
    }
  };

  return (
    <Dialog
      open={isOpen}
      onOpenChange={(open) => {
        if (!open) onClose(false);
      }}
    >
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>{t("sync.cloud.signInTitle")}</DialogTitle>
          <DialogDescription>
            {t("sync.cloud.deviceLinkInstructions")}
          </DialogDescription>
        </DialogHeader>
        <form
          className="grid gap-3 py-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (!sending && !isVerifying)
              void (challengeId ? handleVerify() : requestCode());
          }}
        >
          <Label htmlFor="cloud-email">{t("sync.cloud.email")}</Label>
          <Input
            id="cloud-email"
            type="email"
            autoComplete="email"
            value={email}
            required
            disabled={Boolean(challengeId) || sending}
            onChange={(e) => setEmail(e.target.value)}
          />
          {challengeId && (
            <>
              <Label htmlFor="cloud-code">
                {t("sync.cloud.linkCodeLabel")}
              </Label>
              <Input
                id="cloud-code"
                autoComplete="one-time-code"
                inputMode="numeric"
                pattern="[0-9]{8}"
                required
                maxLength={8}
                value={linkCode}
                onChange={(e) => setLinkCode(e.target.value)}
              />
            </>
          )}
          <LoadingButton type="submit" isLoading={sending || isVerifying}>
            {t(
              challengeId ? "sync.cloud.verifyAndLogin" : "sync.cloud.sendCode",
            )}
          </LoadingButton>
          {challengeId && (
            <Button
              type="button"
              variant="ghost"
              disabled={isVerifying}
              onClick={() => {
                setChallengeId("");
                setLinkCode("");
              }}
            >
              {t("common.buttons.back")}
            </Button>
          )}
        </form>
      </DialogContent>
    </Dialog>
  );
}
