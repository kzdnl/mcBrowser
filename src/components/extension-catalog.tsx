import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  LuArrowUpRight,
  LuFileDown,
  LuKeyRound,
  LuMoon,
  LuSpellCheck,
} from "react-icons/lu";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { translateBackendError } from "@/lib/backend-errors";
import { getBrowserDisplayName, isCrossOsProfile } from "@/lib/browser-utils";
import {
  type CatalogExtension,
  extensionCatalog,
  extensionStoreUrl,
} from "@/lib/extension-catalog";
import { showErrorToast } from "@/lib/toast-utils";
import type { BrowserProfile, DesktopBrowserChoice } from "@/types";

const icons = {
  bitwarden: LuKeyRound,
  darkReader: LuMoon,
  languageTool: LuSpellCheck,
  singleFile: LuFileDown,
};

export function ExtensionCatalog({
  profiles,
  initialProfileId,
  profilesFailed,
  retryProfiles,
  onCreate,
}: {
  profiles: BrowserProfile[] | null;
  initialProfileId?: string;
  profilesFailed: boolean;
  retryProfiles: () => void;
  onCreate?: () => void;
}) {
  const { t } = useTranslation();
  const [available, setAvailable] = useState<DesktopBrowserChoice[] | null>(
    null,
  );
  const [query, setQuery] = useState("");
  const [selection, setSelection] = useState(initialProfileId ?? "");
  const [opening, setOpening] = useState("");
  const [browserError, setBrowserError] = useState(false);
  const busy = useRef(false);
  const loadBrowsers = useCallback(async () => {
    setBrowserError(false);
    try {
      setAvailable(
        await invoke<DesktopBrowserChoice[]>("available_profile_browsers"),
      );
    } catch {
      setBrowserError(true);
    }
  }, []);
  useEffect(() => {
    void loadBrowsers();
  }, [loadBrowsers]);
  const eligible = (profiles ?? []).filter(
    (p) =>
      !p.ephemeral &&
      !p.temporary &&
      !p.extension_group_id &&
      !p.launch_hook &&
      !isCrossOsProfile(p) &&
      available?.some((choice) => choice.id === p.browser),
  );
  // Remember even an automatic choice. A profile disappearing during sync
  // must never redirect a store visit to the remaining profile.
  const soleId = eligible.length === 1 ? eligible[0].id : "";
  useEffect(() => {
    if (soleId) setSelection((id) => id || soleId);
  }, [soleId]);
  const selected = eligible.find((profile) => profile.id === selection);
  const matches = extensionCatalog.filter((item) =>
    `${item.name} ${t(`extensions.catalog.${item.id}`)}`
      .toLocaleLowerCase()
      .includes(query.trim().toLocaleLowerCase()),
  );
  async function visit(item: CatalogExtension) {
    if (!selected || busy.current) return;
    const url = extensionStoreUrl(item, selected.browser);
    if (!url) return;
    busy.current = true;
    setOpening(item.id);
    try {
      await invoke("open_url_with_profile", {
        profileId: selected.id,
        url,
        consentToken: null,
      });
    } catch (error) {
      showErrorToast(translateBackendError(t, error));
    } finally {
      busy.current = false;
      setOpening("");
    }
  }
  return (
    <div className="mt-4 flex min-h-0 flex-col gap-4 overflow-y-auto pe-1">
      <div className="flex flex-wrap items-end gap-3">
        <Input
          type="search"
          className="min-w-44 flex-1"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          aria-label={t("extensions.catalog.search")}
          placeholder={t("extensions.catalog.search")}
        />
        {eligible.length > 0 && (
          <label className="flex max-w-full flex-col gap-1 text-xs text-muted-foreground">
            {t("extensions.catalog.profile")}
            <select
              className="h-9 max-w-full rounded-md border border-input bg-background px-2 text-sm text-foreground"
              disabled={Boolean(opening)}
              value={selected?.id ?? ""}
              onChange={(e) => setSelection(e.target.value)}
            >
              <option value="" disabled>
                {t("extensions.catalog.select")}
              </option>
              {eligible.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} · {getBrowserDisplayName(p.browser)}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>
      {(browserError || profilesFailed) && (
        <div className="flex items-center gap-2 text-sm">
          <span role="alert" className="text-destructive-text">
            {t("extensions.catalog.loadFailed")}
          </span>
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              if (profilesFailed) retryProfiles();
              if (browserError) void loadBrowsers();
            }}
          >
            {t("common.buttons.retry")}
          </Button>
        </div>
      )}
      {!browserError && !profilesFailed && (!profiles || !available) && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("common.buttons.loading")}
        </p>
      )}
      {profiles && available && selection && !selected && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("extensions.catalog.unavailable")}
        </p>
      )}
      {profiles && available && !eligible.length && (
        <div className="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
          {t("extensions.catalog.needProfile")}
          {onCreate && (
            <Button size="sm" variant="outline" onClick={onCreate}>
              {t("header.createProfile")}
            </Button>
          )}
        </div>
      )}
      <p className="text-sm text-muted-foreground">
        {t("extensions.catalog.hint")}
      </p>
      {matches.length === 0 && (
        <p role="status" className="py-5 text-sm text-muted-foreground">
          {t("extensions.catalog.empty")}
        </p>
      )}
      <ul className="grid gap-3 sm:grid-cols-2">
        {matches.map((item) => {
          const Icon = icons[item.id];
          return (
            <li
              key={item.id}
              className="flex items-start gap-3 rounded-xl border border-border p-4"
            >
              <Icon
                aria-hidden="true"
                className="mt-0.5 size-5 shrink-0 text-primary"
              />
              <div className="flex min-w-0 flex-1 flex-col items-start gap-1.5">
                <h3 className="font-medium">{item.name}</h3>
                <p className="flex-1 text-sm text-muted-foreground">
                  {t(`extensions.catalog.${item.id}`)}
                </p>
                <Button
                  size="sm"
                  variant="outline"
                  className="mt-2"
                  disabled={!selected || Boolean(opening)}
                  aria-busy={opening === item.id}
                  aria-label={`${item.name} · ${t("extensions.catalog.open")}`}
                  onClick={() => void visit(item)}
                >
                  {t("extensions.catalog.open")}{" "}
                  <LuArrowUpRight aria-hidden="true" />
                </Button>
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
