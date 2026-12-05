import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { translateBackendError } from "@/lib/backend-errors";
import { showSuccessToast } from "@/lib/toast-utils";

type Profile = {
  id: string;
  name: string;
  ephemeral: boolean;
  temporary: boolean;
};
type Revision = { id: string; at: string; conflict: boolean; deleted: boolean };

export function ProfileSettingsHistory() {
  const { t, i18n } = useTranslation();
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [query, setQuery] = useState({ profileId: "" });
  const { profileId } = query;
  const [revisionId, setRevisionId] = useState("");
  const [revisions, setRevisions] = useState<Revision[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    let current = true;
    invoke<Profile[]>("list_browser_profiles")
      .then((items) => {
        if (current)
          setProfiles(items.filter((p) => !p.ephemeral && !p.temporary));
      })
      .catch((err) => {
        if (current) setError(translateBackendError(t, err));
      });
    return () => {
      current = false;
    };
  }, [t]);

  useEffect(() => {
    let current = true;
    setRevisions([]);
    setRevisionId("");
    setError("");
    if (!query.profileId) {
      setLoading(false);
      return;
    }
    setLoading(true);
    invoke<Revision[]>("cloud_settings_history", query)
      .then((rows) => {
        if (current) setRevisions(rows.filter((row) => !row.deleted));
      })
      .catch((err) => {
        if (current) setError(translateBackendError(t, err));
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    return () => {
      current = false;
    };
  }, [query, t]);

  const save = async () => {
    setBusy(true);
    setError("");
    try {
      const conflict = await invoke<boolean>("cloud_save_settings_revision", {
        profileId,
      });
      showSuccessToast(
        t(conflict ? "account.settingsConflict" : "restorePoints.created"),
      );
      setQuery({ profileId });
    } catch (e) {
      setError(translateBackendError(t, e));
    } finally {
      setBusy(false);
    }
  };
  const restore = async () => {
    setBusy(true);
    setError("");
    try {
      await invoke("cloud_restore_settings_revision", {
        profileId,
        revisionId,
      });
      showSuccessToast(t("restorePoints.restored"));
      setQuery({ profileId });
    } catch (e) {
      setError(translateBackendError(t, e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="grid gap-3 border-t pt-4">
      <h2 className="font-medium">{t("account.settingsHistory")}</h2>
      <p className="text-sm text-muted-foreground">
        {t("account.settingsHistoryFields")}
      </p>
      <select
        className="rounded-md border bg-background p-2 text-sm"
        aria-label={t("common.aria.selectProfile")}
        value={profileId}
        disabled={busy}
        onChange={(event) => setQuery({ profileId: event.target.value })}
      >
        <option value="">{t("common.aria.selectProfile")}</option>
        {profiles.map((profile) => (
          <option key={profile.id} value={profile.id}>
            {profile.name}
          </option>
        ))}
      </select>
      {profileId && (
        <div className="flex flex-wrap items-center gap-2">
          <Button
            variant="outline"
            disabled={busy || loading}
            onClick={() => void save()}
          >
            {t("common.buttons.save")}
          </Button>
          {loading ? (
            <span role="status">{t("common.buttons.loading")}</span>
          ) : revisions.length ? (
            <>
              <select
                className="rounded-md border bg-background p-2 text-sm"
                value={revisionId}
                aria-label={t("account.settingsHistory")}
                disabled={busy}
                onChange={(event) => setRevisionId(event.target.value)}
              >
                <option value="">{t("account.settingsRevision")}</option>
                {revisions.map((row) => (
                  <option key={row.id} value={row.id}>
                    {new Date(row.at).toLocaleString(i18n.language)}
                    {row.conflict ? ` · ${t("account.settingsConflict")}` : ""}
                  </option>
                ))}
              </select>
              <Button
                variant="outline"
                disabled={busy || !revisionId}
                onClick={() => void restore()}
              >
                {t("restorePoints.restore")}
              </Button>
            </>
          ) : (
            !error && (
              <span className="text-sm text-muted-foreground">
                {t("restorePoints.empty")}
              </span>
            )
          )}
        </div>
      )}
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </section>
  );
}
