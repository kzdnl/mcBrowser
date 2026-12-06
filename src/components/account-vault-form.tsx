import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { translateBackendError } from "@/lib/backend-errors";

type VaultState = "new" | "locked" | "ready";

export function AccountVaultForm() {
  const { t } = useTranslation();
  const [state, setState] = useState<VaultState | null>(null);
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const saving = useRef(false);
  const refresh = useCallback(async () => {
    setError("");
    try {
      setState(await invoke<VaultState>("cloud_account_vault_state"));
    } catch (e) {
      setError(translateBackendError(t, e));
    }
  }, [t]);
  useEffect(() => {
    void refresh();
  }, [refresh]);

  async function connect() {
    if (saving.current || !state || state === "ready") return;
    if (state === "new" && confirm !== password) {
      setError(t("settings.encryption.passwordMismatch"));
      return;
    }
    saving.current = true;
    setPending(true);
    setError("");
    try {
      await invoke("set_e2e_password", { password });
      setPassword("");
      setConfirm("");
      setState("ready");
    } catch (e) {
      setError(translateBackendError(t, e));
    } finally {
      saving.current = false;
      setPending(false);
    }
  }
  return (
    <section
      className="grid gap-3 rounded-xl border border-border p-4"
      aria-label={t("account.local.cloud")}
    >
      <h2 className="font-medium">{t("account.local.cloud")}</h2>
      {state === "ready" && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("account.local.ready")}
        </p>
      )}
      {(state === "new" || state === "locked") && (
        <form
          className="grid gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            void connect();
          }}
        >
          <Label htmlFor="account-vault-password">
            {t(
              state === "new"
                ? "account.local.createKey"
                : "account.local.unlock",
            )}
          </Label>
          <Input
            id="account-vault-password"
            type="password"
            autoComplete={state === "new" ? "new-password" : "current-password"}
            minLength={8}
            required
            value={password}
            disabled={pending}
            onChange={(e) => setPassword(e.target.value)}
          />
          {state === "new" && (
            <>
              <Label htmlFor="account-vault-confirm">
                {t("settings.encryption.confirmPlaceholder")}
              </Label>
              <Input
                id="account-vault-confirm"
                type="password"
                autoComplete="new-password"
                minLength={8}
                required
                value={confirm}
                disabled={pending}
                onChange={(e) => setConfirm(e.target.value)}
              />
            </>
          )}
          <Button
            className="justify-self-start"
            type="submit"
            disabled={pending}
          >
            {t("account.local.connect")}
          </Button>
        </form>
      )}
      {!state && !error && <p role="status">{t("common.buttons.loading")}</p>}
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {!state && error && (
        <Button variant="outline" onClick={() => void refresh()}>
          {t("account.refresh")}
        </Button>
      )}
    </section>
  );
}
