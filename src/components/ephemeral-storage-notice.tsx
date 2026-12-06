import { invoke } from "@tauri-apps/api/core";
import { resolveResource } from "@tauri-apps/api/path";
import { openPath } from "@tauri-apps/plugin-opener";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuTriangleAlert } from "react-icons/lu";
import { Button } from "@/components/ui/button";
import { showErrorToast } from "@/lib/toast-utils";
import { cn } from "@/lib/utils";

interface EphemeralStorageStatus {
  in_memory: boolean;
  reason: "winfsp_missing" | "winfsp_error" | null;
}

/** Shown when this computer cannot keep ephemeral profiles in memory. */
export function EphemeralStorageNotice({ className }: { className?: string }) {
  const { t } = useTranslation();
  const [status, setStatus] = useState<EphemeralStorageStatus | null>(null);

  useEffect(() => {
    let active = true;
    invoke<EphemeralStorageStatus>("get_ephemeral_storage_status")
      .then((next) => {
        if (active) setStatus(next);
      })
      .catch((error: unknown) => {
        console.error("Failed to read ephemeral storage status", error);
      });
    return () => {
      active = false;
    };
  }, []);

  if (!status || status.in_memory) return null;

  return (
    <div
      role="note"
      className={cn(
        "flex items-start gap-2 text-xs text-warning-text",
        className,
      )}
    >
      <LuTriangleAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden />
      <p>
        {t(
          status.reason === "winfsp_error"
            ? "ephemeralStorage.winfspError"
            : "ephemeralStorage.onDisk",
        )}{" "}
        {status.reason && (
          <Button
            type="button"
            variant="link"
            className="h-auto p-0 text-xs"
            onClick={() =>
              void resolveResource("runtime/optional/winfsp.msi")
                .then((file) => openPath(file))
                .catch((error: unknown) => showErrorToast(String(error)))
            }
          >
            {t("ephemeralStorage.download")}
          </Button>
        )}
      </p>
    </div>
  );
}
