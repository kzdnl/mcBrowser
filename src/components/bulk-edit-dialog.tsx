import { invoke } from "@tauri-apps/api/core";
import * as React from "react";
import { useTranslation } from "react-i18next";
import { DnsServerField } from "@/components/dns-server-field";
import { ProfileStatusChip } from "@/components/profile-statuses-dialog";
import { AnimatedSwitch } from "@/components/ui/animated-switch";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { translateBackendError } from "@/lib/backend-errors";
import { getBrowserDisplayName, isCrossOsProfile } from "@/lib/browser-utils";
import { DNS_BLOCKLIST_LEVELS } from "@/lib/dns-blocklist-levels";
import { linesFromText } from "@/lib/lines";
import { showErrorToast, showSuccessToast } from "@/lib/toast-utils";
import { cn } from "@/lib/utils";
import type { BrowserProfile, ProfileStatus } from "@/types";

type Field =
  | "status"
  | "tagsAdd"
  | "tagsRemove"
  | "note"
  | "dnsBlocklist"
  | "dnsServer"
  | "bypassRules"
  | "startPages"
  | "clearOnClose"
  | "webrtc"
  | "blockImages"
  | "blockWebgl"
  | "randomize"
  | "restoreSession"
  | "newDevice";

const NONE = "__none__";

function tagsFrom(text: string): string[] {
  return text
    .split(",")
    .map((tag) => tag.trim())
    .filter(Boolean);
}

function Row({
  field,
  label,
  enabled,
  onToggle,
  children,
}: {
  field: Field;
  label: string;
  enabled: boolean;
  onToggle: (field: Field, on: boolean) => void;
  children?: React.ReactNode;
}) {
  const id = `bulk-edit-${field}`;
  return (
    <div
      className="flex items-start gap-3 py-1.5"
      data-slot="bulk-edit-row"
      data-field={field}
    >
      <Checkbox
        id={id}
        checked={enabled}
        onCheckedChange={(checked) => onToggle(field, checked === true)}
        className="mt-0.5"
      />
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        <label
          htmlFor={id}
          className={cn(
            "text-sm",
            enabled ? "text-foreground" : "text-muted-foreground",
          )}
        >
          {label}
        </label>
        {enabled && children}
      </div>
    </div>
  );
}

function OnOff({
  value,
  onChange,
}: {
  value: boolean;
  onChange: (value: boolean) => void;
}) {
  return <AnimatedSwitch checked={value} onCheckedChange={onChange} />;
}

interface BulkEditProps {
  isOpen: boolean;
  onClose: () => void;
  profileIds: string[];
  profiles: BrowserProfile[];
  statuses: ProfileStatus[];
}

function canClearOnClose(p: BrowserProfile) {
  return (
    !p.ephemeral &&
    !p.temporary &&
    !p.password_protected &&
    !isCrossOsProfile(p)
  );
}

export function BulkEditDialog(props: BulkEditProps) {
  if (!props.isOpen) return null;
  const ids = new Set(props.profileIds);
  const selected = props.profiles.filter((profile) => ids.has(profile.id));
  const allowAdvanced =
    selected.length === ids.size &&
    selected.length > 0 &&
    selected.every((p) => p.browser === "wayfern");
  if (selected.length === 1 && ids.size === 1 && !allowAdvanced) {
    return (
      <SingleProfileEditor
        key={selected[0].id}
        profile={selected[0]}
        statuses={props.statuses}
        onClose={props.onClose}
      />
    );
  }
  return (
    <BulkFields
      key={props.profileIds.join(",")}
      {...props}
      allowAdvanced={allowAdvanced}
      allowClear={
        selected.length === ids.size &&
        selected.length > 0 &&
        selected.every(canClearOnClose)
      }
    />
  );
}

function SingleProfileEditor({
  profile,
  statuses,
  onClose,
}: {
  profile: BrowserProfile;
  statuses: ProfileStatus[];
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [original] = React.useState(profile);
  const [clearOnClose, setClearOnClose] = React.useState(
    !!profile.clear_on_close,
  );
  const [status, setStatus] = React.useState(original.status_id ?? NONE);
  const [tags, setTags] = React.useState((original.tags ?? []).join(", "));
  const [note, setNote] = React.useState(original.note ?? "");
  const [pages, setPages] = React.useState(
    (original.start_urls ?? []).join("\n"),
  );
  const [saving, setSaving] = React.useState(false);
  const patch: Record<string, unknown> = {};
  if ((original.status_id ?? NONE) !== status)
    patch.status_id = status === NONE ? null : status;
  if (canClearOnClose(profile) && !!original.clear_on_close !== clearOnClose)
    patch.clear_on_close = clearOnClose;
  const previous = original.tags ?? [];
  const next = tagsFrom(tags);
  const added = next.filter((tag) => !previous.includes(tag));
  const removed = previous.filter((tag) => !next.includes(tag));
  if (added.length) patch.tags_add = added;
  if (removed.length) patch.tags_remove = removed;
  if ((original.note ?? "") !== note.trim()) patch.note = note.trim() || null;
  if (
    JSON.stringify(original.start_urls ?? []) !==
    JSON.stringify(linesFromText(pages))
  )
    patch.start_urls = linesFromText(pages);
  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (saving || !Object.keys(patch).length) return;
    setSaving(true);
    try {
      await invoke<number>("bulk_update_profiles", {
        profileIds: [original.id],
        patch,
      });
      onClose();
    } catch (error) {
      showErrorToast(translateBackendError(t, error));
    } finally {
      setSaving(false);
    }
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !saving) onClose();
      }}
    >
      <DialogContent
        className="flex max-h-[85vh] max-w-lg flex-col"
        data-slot="bulk-edit-dialog"
      >
        <DialogHeader>
          <DialogTitle>{profile.name}</DialogTitle>
          <DialogDescription>
            {getBrowserDisplayName(profile.browser)}
          </DialogDescription>
        </DialogHeader>
        <form className="flex min-h-0 flex-col gap-5" onSubmit={save}>
          <div className="grid min-h-0 gap-4 overflow-y-auto px-1 pb-1">
            <div className="grid gap-1.5">
              <Label htmlFor="edit-status">{t("profileStatuses.column")}</Label>
              <Select value={status} onValueChange={setStatus}>
                <SelectTrigger
                  id="edit-status"
                  variant="soft"
                  className="w-full"
                >
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={NONE}>
                    {t("profileStatuses.none")}
                  </SelectItem>
                  {statuses.map((item) => (
                    <SelectItem key={item.id} value={item.id}>
                      <ProfileStatusChip status={item} />
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="edit-tags">{t("profileInfo.fields.tags")}</Label>
              <Input
                id="edit-tags"
                variant="soft"
                value={tags}
                onChange={(e) => setTags(e.target.value)}
                placeholder={t("bulkEdit.tagsPlaceholder")}
              />
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="edit-pages">
                {t("profileInfo.sections.startPages")}
              </Label>
              <Textarea
                id="edit-pages"
                variant="soft"
                rows={2}
                value={pages}
                onChange={(e) => setPages(e.target.value)}
                placeholder={t("startPages.placeholder")}
                spellCheck={false}
              />
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="edit-note">{t("profileInfo.fields.note")}</Label>
              <Textarea
                id="edit-note"
                variant="soft"
                rows={2}
                value={note}
                onChange={(e) => setNote(e.target.value)}
              />
            </div>
            {canClearOnClose(profile) && (
              <div className="flex items-center justify-between gap-4 rounded-lg bg-foreground/5 p-3">
                <div>
                  <Label htmlFor="edit-clear">{t("clearOnClose.label")}</Label>
                  <p
                    id="edit-clear-hint"
                    className="mt-1 text-xs text-muted-foreground"
                  >
                    {t("clearOnClose.description")}
                  </p>
                </div>
                <AnimatedSwitch
                  id="edit-clear"
                  aria-label={t("clearOnClose.label")}
                  aria-describedby="edit-clear-hint"
                  disabled={saving}
                  checked={clearOnClose}
                  onCheckedChange={setClearOnClose}
                />
              </div>
            )}
          </div>
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              disabled={saving}
              onClick={onClose}
            >
              {t("common.buttons.cancel")}
            </Button>
            <Button
              type="submit"
              data-slot="bulk-edit-apply"
              disabled={saving || !Object.keys(patch).length}
            >
              {t("common.buttons.save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function BulkFields({
  isOpen,
  onClose,
  profileIds,
  statuses,
  allowAdvanced,
  allowClear,
}: BulkEditProps & { allowAdvanced: boolean; allowClear: boolean }) {
  const { t } = useTranslation();
  const [enabled, setEnabled] = React.useState<Set<Field>>(new Set());
  const [statusId, setStatusId] = React.useState<string>(NONE);
  const [tagsAdd, setTagsAdd] = React.useState("");
  const [tagsRemove, setTagsRemove] = React.useState("");
  const [note, setNote] = React.useState("");
  const [dnsBlocklist, setDnsBlocklist] = React.useState<string>(NONE);
  const [dnsServer, setDnsServer] = React.useState("");
  const [dnsServerValid, setDnsServerValid] = React.useState(true);
  const [bypassRules, setBypassRules] = React.useState("");
  const [startPages, setStartPages] = React.useState("");
  const [clearOnClose, setClearOnClose] = React.useState(false);
  const [webrtc, setWebrtc] = React.useState("auto");
  const [blockImages, setBlockImages] = React.useState(false);
  const [blockWebgl, setBlockWebgl] = React.useState(false);
  const [randomize, setRandomize] = React.useState(false);
  const [restoreSession, setRestoreSession] = React.useState(true);
  const [isSaving, setIsSaving] = React.useState(false);

  React.useEffect(() => {
    if (!isOpen) return;
    setEnabled(new Set());
    setStatusId(NONE);
    setTagsAdd("");
    setTagsRemove("");
    setNote("");
    setDnsBlocklist(NONE);
    setDnsServer("");
    setBypassRules("");
    setStartPages("");
    setClearOnClose(false);
    setWebrtc("auto");
    setBlockImages(false);
    setBlockWebgl(false);
    setRandomize(false);
    setRestoreSession(true);
  }, [isOpen]);

  const toggle = (field: Field, on: boolean) => {
    setEnabled((current) => {
      const next = new Set(current);
      if (on) next.add(field);
      else next.delete(field);
      return next;
    });
  };
  const has = (field: Field) => enabled.has(field);

  const buildPatch = () => {
    const patch: Record<string, unknown> = {};
    if (has("status")) patch.status_id = statusId === NONE ? null : statusId;
    if (has("tagsAdd")) patch.tags_add = tagsFrom(tagsAdd);
    if (has("tagsRemove")) patch.tags_remove = tagsFrom(tagsRemove);
    if (has("note")) patch.note = note.trim() || null;
    if (has("dnsBlocklist"))
      patch.dns_blocklist = dnsBlocklist === NONE ? null : dnsBlocklist;
    if (has("dnsServer")) patch.dns_server = dnsServer.trim() || null;
    if (has("bypassRules"))
      patch.proxy_bypass_rules = linesFromText(bypassRules);
    if (has("startPages")) patch.start_urls = linesFromText(startPages);
    if (allowClear && has("clearOnClose")) patch.clear_on_close = clearOnClose;
    if (has("webrtc")) patch.webrtc_mode = webrtc;
    if (has("blockImages")) patch.block_images = blockImages;
    if (has("blockWebgl")) patch.block_webgl = blockWebgl;
    if (has("randomize")) patch.randomize_fingerprint_on_launch = randomize;
    if (has("restoreSession")) patch.restore_session = restoreSession;
    if (has("newDevice")) patch.new_device = true;
    return patch;
  };

  const apply = async () => {
    setIsSaving(true);
    try {
      const changed = await invoke<number>("bulk_update_profiles", {
        profileIds,
        patch: buildPatch(),
      });
      showSuccessToast(t("bulkEdit.applied", { count: changed }));
      onClose();
    } catch (error) {
      showErrorToast(translateBackendError(t, error));
    } finally {
      setIsSaving(false);
    }
  };

  const blocked = has("dnsServer") && !dnsServerValid;

  return (
    <Dialog open={isOpen} onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        className="flex max-h-[85vh] max-w-lg flex-col"
        data-slot="bulk-edit-dialog"
      >
        <DialogHeader>
          <DialogTitle>{t("bulkEdit.title")}</DialogTitle>
          <DialogDescription>{t("bulkEdit.description")}</DialogDescription>
        </DialogHeader>
        <div className="-mx-1 min-h-0 flex-1 divide-y divide-border/50 overflow-y-auto px-1">
          <Row
            field="status"
            label={t("profileStatuses.column")}
            enabled={has("status")}
            onToggle={toggle}
          >
            <Select value={statusId} onValueChange={setStatusId}>
              <SelectTrigger variant="soft" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={NONE}>
                  {t("profileStatuses.none")}
                </SelectItem>
                {statuses.map((status) => (
                  <SelectItem key={status.id} value={status.id}>
                    <ProfileStatusChip status={status} />
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Row>
          <Row
            field="tagsAdd"
            label={t("bulkEdit.tagsAdd")}
            enabled={has("tagsAdd")}
            onToggle={toggle}
          >
            <Input
              variant="soft"
              value={tagsAdd}
              onChange={(event) => setTagsAdd(event.target.value)}
              placeholder={t("bulkEdit.tagsPlaceholder")}
            />
          </Row>
          <Row
            field="tagsRemove"
            label={t("bulkEdit.tagsRemove")}
            enabled={has("tagsRemove")}
            onToggle={toggle}
          >
            <Input
              variant="soft"
              value={tagsRemove}
              onChange={(event) => setTagsRemove(event.target.value)}
              placeholder={t("bulkEdit.tagsPlaceholder")}
            />
          </Row>
          <Row
            field="note"
            label={t("profileTable.noteHeader")}
            enabled={has("note")}
            onToggle={toggle}
          >
            <Textarea
              variant="soft"
              value={note}
              onChange={(event) => setNote(event.target.value)}
              placeholder={t("bulkEdit.notePlaceholder")}
              rows={2}
            />
          </Row>
          <Row
            field="startPages"
            label={t("profileInfo.sections.startPages")}
            enabled={has("startPages")}
            onToggle={toggle}
          >
            <Textarea
              variant="soft"
              value={startPages}
              onChange={(event) => setStartPages(event.target.value)}
              placeholder={t("startPages.placeholder")}
              rows={3}
              spellCheck={false}
              className="font-mono text-xs"
            />
          </Row>
          {allowClear && (
            <Row
              field="clearOnClose"
              label={t("clearOnClose.label")}
              enabled={has("clearOnClose")}
              onToggle={toggle}
            >
              <p className="mb-2 text-xs text-muted-foreground">
                {t("clearOnClose.description")}
              </p>
              <OnOff value={clearOnClose} onChange={setClearOnClose} />
            </Row>
          )}
          {allowAdvanced && (
            <details className="pt-2">
              <summary className="cursor-pointer rounded-md py-2 text-sm font-medium">
                {t("createProfile.advancedOptions")}
              </summary>
              <Row
                field="dnsBlocklist"
                label={t("dnsBlocklist.title")}
                enabled={has("dnsBlocklist")}
                onToggle={toggle}
              >
                <Select value={dnsBlocklist} onValueChange={setDnsBlocklist}>
                  <SelectTrigger variant="soft" className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={NONE}>
                      {t("dnsBlocklist.none")}
                    </SelectItem>
                    {DNS_BLOCKLIST_LEVELS.map((level) => (
                      <SelectItem key={level.value} value={level.value}>
                        {t(level.labelKey)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </Row>
              <Row
                field="dnsServer"
                label={t("dnsServer.label")}
                enabled={has("dnsServer")}
                onToggle={toggle}
              >
                <DnsServerField
                  id="bulk-edit-dns-server-value"
                  value={dnsServer}
                  onChange={setDnsServer}
                  onValidityChange={setDnsServerValid}
                />
              </Row>
              <Row
                field="bypassRules"
                label={t("profileInfo.network.bypassRulesTitle")}
                enabled={has("bypassRules")}
                onToggle={toggle}
              >
                <Textarea
                  variant="soft"
                  aria-label={t("profileInfo.network.bypassRulesTitle")}
                  value={bypassRules}
                  onChange={(event) => setBypassRules(event.target.value)}
                  placeholder={t("profileInfo.network.rulePlaceholder")}
                  rows={3}
                  spellCheck={false}
                  className="font-mono text-xs"
                />
              </Row>
              <Row
                field="webrtc"
                label={t("fingerprint.webrtcModeLabel")}
                enabled={has("webrtc")}
                onToggle={toggle}
              >
                <Select value={webrtc} onValueChange={setWebrtc}>
                  <SelectTrigger variant="soft" className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {(["auto", "tcp_only", "block"] as const).map((mode) => (
                      <SelectItem key={mode} value={mode}>
                        {t(`fingerprint.webrtcMode.${mode}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </Row>
              <Row
                field="blockImages"
                label={t("fingerprint.blockImages")}
                enabled={has("blockImages")}
                onToggle={toggle}
              >
                <OnOff value={blockImages} onChange={setBlockImages} />
              </Row>
              <Row
                field="blockWebgl"
                label={t("fingerprint.blockWebGL")}
                enabled={has("blockWebgl")}
                onToggle={toggle}
              >
                <OnOff value={blockWebgl} onChange={setBlockWebgl} />
              </Row>
              <Row
                field="randomize"
                label={t("fingerprint.generateRandomOnLaunch")}
                enabled={has("randomize")}
                onToggle={toggle}
              >
                <OnOff value={randomize} onChange={setRandomize} />
              </Row>
              <Row
                field="restoreSession"
                label={t("fingerprint.restoreSession")}
                enabled={has("restoreSession")}
                onToggle={toggle}
              >
                <OnOff value={restoreSession} onChange={setRestoreSession} />
              </Row>
              <Row
                field="newDevice"
                label={t("bulkEdit.newDevice")}
                enabled={has("newDevice")}
                onToggle={toggle}
              >
                <p className="text-xs text-muted-foreground">
                  {t("bulkEdit.newDeviceDescription")}
                </p>
              </Row>
            </details>
          )}
        </div>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose} disabled={isSaving}>
            {t("common.buttons.cancel")}
          </Button>
          <Button
            data-slot="bulk-edit-apply"
            onClick={() => void apply()}
            disabled={isSaving || enabled.size === 0 || blocked}
          >
            {t("bulkEdit.apply", { count: profileIds.length })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
