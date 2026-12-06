import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { LuLayoutGrid } from "react-icons/lu";
import { EntityEmptyState } from "@/components/entity-empty-state";
import { FOCUS_RING } from "@/components/ui/focus-ring";
import { useProfilePreviews } from "@/hooks/use-profile-previews";
import { showProfileWindow } from "@/lib/agent-console";
import { translateBackendError } from "@/lib/backend-errors";
import { getProfileIcon } from "@/lib/browser-utils";
import { showErrorToast } from "@/lib/toast-utils";
import { cn } from "@/lib/utils";
import type { BrowserProfile } from "@/types";

export function ProfilePreviewsPage({
  profiles,
  runningProfileIds,
}: {
  profiles: BrowserProfile[];
  runningProfileIds: ReadonlySet<string>;
}) {
  const { t } = useTranslation();
  const running = useMemo(
    () =>
      profiles
        .filter((profile) => runningProfileIds.has(profile.id))
        .sort((a, b) => a.name.localeCompare(b.name)),
    [profiles, runningProfileIds],
  );
  const previews = useProfilePreviews(
    running
      .filter((profile) => profile.browser === "wayfern")
      .map((profile) => profile.id),
    running.some((profile) => profile.browser === "wayfern"),
  );

  const show = (profile: BrowserProfile) => {
    void showProfileWindow(profile.id).catch((error: unknown) => {
      showErrorToast(translateBackendError(t, error));
    });
  };

  return (
    <div
      data-slot="profile-previews"
      className="flex min-h-0 flex-1 flex-col overflow-y-auto px-6 pt-4 pb-8"
    >
      <div className="mx-auto flex w-full max-w-5xl flex-1 flex-col gap-4">
        {running.length === 0 ? (
          <EntityEmptyState
            entity="previews"
            icon={LuLayoutGrid}
            title={t("previews.empty")}
            description={t("previews.emptyBody")}
          />
        ) : (
          <>
            <p className="text-xs text-muted-foreground">
              {t("previews.description")}
            </p>
            <ul className="grid grid-cols-[repeat(auto-fill,minmax(16rem,1fr))] gap-x-4 gap-y-5">
              {running.map((profile) => {
                const preview = previews[profile.id];
                const Icon = getProfileIcon(profile);
                return (
                  <li key={profile.id}>
                    <button
                      type="button"
                      data-slot="profile-preview"
                      data-profile-id={profile.id}
                      onClick={() => show(profile)}
                      aria-label={t("commandPalette.actions.showWindow", {
                        name: profile.name,
                      })}
                      className={cn(
                        "group flex w-full cursor-pointer flex-col gap-2 rounded-xl text-left",
                        FOCUS_RING,
                      )}
                    >
                      <span className="relative block aspect-[16/10] w-full overflow-hidden rounded-xl bg-foreground/5">
                        {preview ? (
                          <img
                            src={preview.image}
                            alt=""
                            className="size-full object-cover object-top transition-transform duration-300 ease-out group-hover:scale-[1.02] motion-reduce:transition-none"
                          />
                        ) : (
                          <span className="grid size-full place-items-center text-muted-foreground">
                            <Icon aria-hidden="true" className="size-8" />
                          </span>
                        )}
                      </span>
                      <span className="flex min-w-0 items-baseline gap-2 px-0.5">
                        <span className="truncate text-sm font-medium">
                          {profile.name}
                        </span>
                        {preview?.host && (
                          <span className="truncate text-xs text-muted-foreground">
                            {preview.host}
                          </span>
                        )}
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
          </>
        )}
      </div>
    </div>
  );
}
