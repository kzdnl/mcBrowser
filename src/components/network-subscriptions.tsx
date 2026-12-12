import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuRefreshCw, LuTrash2 } from "react-icons/lu";
import { toast } from "sonner";
import { DeleteConfirmationDialog } from "@/components/delete-confirmation-dialog";
import { ProxyCheckButton } from "@/components/proxy-check-button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { RippleButton } from "@/components/ui/ripple";
import type { StoredProxy } from "@/types";

interface Subscription {
  id: string;
  name: string;
  remote: boolean;
  base64: boolean;
  checked_at: number;
  servers: StoredProxy[];
  error: string | null;
}

function Servers({
  feed,
  preview = false,
}: {
  feed: Subscription;
  preview?: boolean;
}) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const term = query.trim().toLowerCase();
  const rows = feed.servers.filter(({ name, proxy_settings: s }) =>
    [name, s.host, s.proxy_type, String(s.port)].some((value) =>
      value.toLowerCase().includes(term),
    ),
  );
  const [limit, setLimit] = useState(30);
  return (
    <div className="space-y-2 pt-3">
      {feed.servers.length > 10 && (
        <Input
          aria-label={t("common.buttons.search")}
          placeholder={t("common.buttons.search")}
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setLimit(30);
          }}
        />
      )}
      <div className="max-h-72 divide-y overflow-auto">
        {rows.slice(0, limit).map((proxy) => (
          <div
            className="flex flex-wrap items-center justify-between gap-2 py-2 text-sm"
            key={proxy.id}
          >
            <span
              className="min-w-0 flex-1 truncate font-medium"
              title={proxy.name}
            >
              {proxy.name}
            </span>
            <span className="rounded bg-muted px-2 py-0.5 text-xs uppercase">
              {proxy.proxy_settings.proxy_type}
            </span>
            <span className="font-mono text-xs text-muted-foreground">
              {proxy.proxy_settings.host}:{proxy.proxy_settings.port}
            </span>
            {!preview && <ProxyCheckButton proxy={proxy} variant="status" />}
          </div>
        ))}
        {rows.length === 0 && (
          <p className="py-2 text-sm text-muted-foreground">
            {t("proxies.subscriptions.noMatch")}
          </p>
        )}
        {limit < rows.length && (
          <RippleButton
            size="sm"
            variant="ghost"
            onClick={() => setLimit(limit + 30)}
          >
            {t("proxies.subscriptions.more")}
          </RippleButton>
        )}
      </div>
    </div>
  );
}

export function NetworkSubscriptions() {
  const { t, i18n } = useTranslation();
  const [feeds, setFeeds] = useState<Subscription[] | null>(null);
  const [input, setInput] = useState("");
  const [name, setName] = useState("");
  const [preview, setPreview] = useState<Subscription | null>(null);
  const [removing, setRemoving] = useState<Subscription | null>(null);
  const [opened, setOpened] = useState("");
  const [pending, setPending] = useState("");
  const [error, setError] = useState("");
  const [loadError, setLoadError] = useState(false);
  const load = useCallback(async () => {
    try {
      setFeeds(await invoke<Subscription[]>("list_network_subscriptions"));
      setLoadError(false);
    } catch {
      setLoadError(true);
    }
  }, []);
  useEffect(() => {
    const unlisten = listen("stored-proxies-changed", () => void load());
    void load();
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [load]);

  function message(reason: string) {
    const [first, second] = reason.split(":");
    const key = second ?? first;
    const text = t(`proxies.subscriptions.${key}`, {
      defaultValue: t(`backendErrors.vlessUnsupported.${key}`, {
        defaultValue: t("proxies.subscriptions.format"),
      }),
    });
    return second
      ? t("proxies.subscriptions.line", { line: first, reason: text })
      : text;
  }

  async function run(
    action: "preview" | "save" | "delete" | "refresh",
    id?: string,
  ) {
    setPending(id ?? action);
    setError("");
    try {
      if (action === "preview") {
        setPreview(
          await invoke<Subscription>("preview_network_subscription", {
            input,
            name,
          }),
        );
      } else {
        if (action === "save") {
          await invoke("save_network_subscription", { id });
          setInput("");
          setName("");
          setPreview(null);
        } else if (action === "refresh") {
          await invoke("refresh_network_subscription", { id });
        } else {
          await invoke("delete_network_subscription", { id });
        }
        await load();
        toast.success(t("common.buttons.saved"));
      }
    } catch (e) {
      if (action === "save") setPreview(null);
      setError(typeof e === "string" ? e : "vault");
    } finally {
      setPending("");
      setRemoving(null);
    }
  }

  return (
    <div className="space-y-4 pb-4">
      <section className="space-y-3 rounded-xl border bg-card p-4">
        <p className="text-sm text-muted-foreground">
          {t("proxies.subscriptions.help")}
        </p>
        <div className="flex flex-wrap items-end gap-3">
          <div className="min-w-40 flex-1 space-y-1.5">
            <Label htmlFor="subscription-name">{t("common.labels.name")}</Label>
            <Input
              id="subscription-name"
              autoComplete="off"
              maxLength={100}
              disabled={!!pending || !!preview}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </div>
          <div className="min-w-52 flex-[2] space-y-1.5">
            <Label htmlFor="subscription-links">
              {t("proxies.subscriptions.source")}
            </Label>
            <Input
              id="subscription-links"
              type="password"
              autoComplete="off"
              spellCheck={false}
              placeholder="https://… · vless://… · Base64"
              disabled={!!pending || !!preview}
              value={input}
              onChange={(e) => setInput(e.target.value)}
              onPaste={(e) => {
                // A password input strips line breaks from a pasted list.
                e.preventDefault();
                setInput(e.clipboardData.getData("text/plain"));
              }}
            />
          </div>
          {!preview && (
            <RippleButton
              disabled={!!pending || !input.trim() || !name.trim()}
              onClick={() => void run("preview")}
            >
              {pending === "preview"
                ? t("common.buttons.loading")
                : t("proxies.exportDialog.preview")}
            </RippleButton>
          )}
        </div>
        {preview && (
          <div>
            <div className="text-sm font-medium">
              {preview.remote ? "HTTPS · " : ""}
              {preview.base64 ? "Base64" : "TXT"} · {preview.servers.length}
            </div>
            <Servers feed={preview} preview />
            <p className="py-2 text-xs text-muted-foreground">
              {t("proxies.form.firstHopLinkNote")}
            </p>
            <div className="flex justify-end gap-2">
              <RippleButton
                variant="ghost"
                disabled={!!pending}
                onClick={() => setPreview(null)}
              >
                {t("common.buttons.back")}
              </RippleButton>
              <RippleButton
                disabled={!!pending}
                onClick={() => void run("save", preview.id)}
              >
                {pending
                  ? t("common.buttons.saving")
                  : t("common.buttons.save")}
              </RippleButton>
            </div>
          </div>
        )}
        {error && (
          <p role="alert" className="text-sm text-destructive-text">
            {message(error)}
          </p>
        )}
      </section>
      {loadError ? (
        <div
          role="alert"
          className="flex items-center gap-2 text-sm text-destructive-text"
        >
          {message("vault")}
          <RippleButton variant="outline" onClick={() => void load()}>
            {t("common.buttons.retry")}
          </RippleButton>
        </div>
      ) : feeds === null ? (
        <p role="status">{t("common.buttons.loading")}</p>
      ) : feeds.length === 0 ? (
        <p className="py-4 text-center text-sm text-muted-foreground">
          {t("proxies.subscriptions.empty")}
        </p>
      ) : (
        feeds.map((feed) => (
          <section key={feed.id} className="rounded-xl border bg-card p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="min-w-0 flex-1">
                <h3 className="truncate text-sm font-medium">{feed.name}</h3>
                <p className="text-xs text-muted-foreground">
                  {feed.remote ? "HTTPS · " : ""}
                  {feed.base64 ? "Base64" : "TXT"} ·{" "}
                  {new Date(feed.checked_at * 1000).toLocaleString(
                    i18n.language,
                  )}
                </p>
              </div>
              {feed.remote && (
                <RippleButton
                  size="sm"
                  variant="soft"
                  disabled={!!pending}
                  onClick={() => void run("refresh", feed.id)}
                >
                  <LuRefreshCw />
                  {pending === feed.id
                    ? t("common.buttons.loading")
                    : t("common.buttons.refresh")}
                </RippleButton>
              )}
              <RippleButton
                size="sm"
                variant="ghost"
                aria-label={`${t("common.buttons.delete")} ${feed.name}`}
                disabled={!!pending}
                onClick={() => setRemoving(feed)}
              >
                <LuTrash2 />
              </RippleButton>
            </div>
            {feed.error && (
              <p className="py-1 text-sm text-destructive-text">
                {message(feed.error)}
              </p>
            )}
            <details
              className="mt-2"
              open={opened === feed.id}
              onToggle={(e) => {
                if (e.currentTarget.open) setOpened(feed.id);
                else setOpened((id) => (id === feed.id ? "" : id));
              }}
            >
              <summary className="cursor-pointer text-sm text-primary-text">
                {t("proxies.subscriptions.servers")} · {feed.servers.length}
              </summary>
              {opened === feed.id && <Servers feed={feed} />}
            </details>
          </section>
        ))
      )}
      <DeleteConfirmationDialog
        isOpen={!!removing}
        onClose={() => setRemoving(null)}
        onConfirm={() => run("delete", removing?.id)}
        isLoading={!!pending}
        title={`${t("common.buttons.delete")} · ${removing?.name ?? ""}`}
        description={t("proxies.subscriptions.remove")}
      />
    </div>
  );
}
