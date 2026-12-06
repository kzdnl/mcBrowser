import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { AccountVaultForm } from "@/components/account-vault-form";
import { ProfileSettingsHistory } from "@/components/profile-settings-history";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { useCloudAuth } from "@/hooks/use-cloud-auth";
import { translateBackendError } from "@/lib/backend-errors";

interface Device {
  id: string;
  name: string;
  current: boolean;
  lastUsed: string;
}
interface AccountPageProps {
  isOpen: boolean;
  onClose: () => void;
  subPage?: boolean;
  onOpenSignIn: () => void;
}

export function AccountPage({
  isOpen,
  onClose,
  subPage,
  onOpenSignIn,
}: AccountPageProps) {
  const { t, i18n } = useTranslation();
  const { user, isLoading, logout } = useCloudAuth();
  const [devices, setDevices] = useState<Device[]>([]);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const refresh = useCallback(async () => {
    setPending(true);
    setError("");
    try {
      setDevices(await invoke<Device[]>("cloud_list_devices"));
    } catch (e) {
      setError(translateBackendError(t, e));
    } finally {
      setPending(false);
    }
  }, [t]);
  const accountId = user?.id;
  useEffect(() => {
    setDevices([]);
    if (isOpen && accountId) void refresh();
  }, [isOpen, accountId, refresh]);
  const revoke = async (device?: Device) => {
    setPending(true);
    setError("");
    try {
      if (!device) {
        await invoke("cloud_logout_all");
        setDevices([]);
      } else if (device.current) {
        await logout();
        setDevices([]);
      } else {
        await invoke("cloud_revoke_device", { id: device.id });
        await refresh();
      }
    } catch (e) {
      setError(translateBackendError(t, e));
    } finally {
      setPending(false);
    }
  };
  return (
    <Dialog
      open={isOpen}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      subPage={subPage}
    >
      <DialogContent className="mx-auto flex max-h-[85vh] w-full max-w-2xl flex-col gap-5 overflow-y-auto">
        <DialogTitle>{t("account.tabs.account")}</DialogTitle>
        {isLoading ? (
          <p role="status">{t("common.buttons.loading")}</p>
        ) : user ? (
          <>
            <p className="text-sm text-muted-foreground">{user.email}</p>
            <AccountVaultForm key={user.id} />
            <div className="flex items-center justify-between gap-3">
              <h2 className="font-medium">{t("account.devicesTitle")}</h2>
              <Button
                variant="outline"
                disabled={pending}
                onClick={() => void refresh()}
              >
                {t("account.refresh")}
              </Button>
            </div>
            {pending && <p role="status">{t("common.buttons.loading")}</p>}
            <ul className="divide-y divide-border">
              {devices.map((device) => (
                <li
                  key={device.id}
                  className="flex items-center justify-between gap-4 py-3"
                >
                  <div>
                    <p>
                      {device.name}{" "}
                      {device.current && (
                        <span className="text-sm text-muted-foreground">
                          · {t("account.thisDevice")}
                        </span>
                      )}
                    </p>
                    <time
                      className="text-sm text-muted-foreground"
                      dateTime={device.lastUsed}
                    >
                      {new Date(device.lastUsed).toLocaleString(i18n.language)}
                    </time>
                  </div>
                  <Button
                    variant="outline"
                    disabled={pending}
                    onClick={() => void revoke(device)}
                  >
                    {device.current
                      ? t("account.logout")
                      : t("account.revokeDevice")}
                  </Button>
                </li>
              ))}
            </ul>
            <ProfileSettingsHistory key={user.id} />
            <Button
              className="self-start"
              variant="outline"
              disabled={pending}
              onClick={() => void revoke()}
            >
              {t("account.logoutAll")}
            </Button>
          </>
        ) : (
          <section className="grid gap-3 rounded-xl border border-border p-4">
            <h2 className="font-medium">{t("account.local.guest")}</h2>
            <p className="text-sm text-muted-foreground">
              {t("account.local.guestHint")}
            </p>
            <Button className="justify-self-start" onClick={onOpenSignIn}>
              {t("account.local.connect")}
            </Button>
          </section>
        )}
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
      </DialogContent>
    </Dialog>
  );
}
