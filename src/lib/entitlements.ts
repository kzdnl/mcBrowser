import type { CloudUser, Entitlements } from "@/types";

const NONE: Entitlements = {
  active: false,
  browserAutomation: false,
  crossOsFingerprints: false,
  cloudBackup: false,
  teamCollaboration: false,
  cookieBot: false,
  remoteInteractive: false,
  remoteControl: false,
  scheduledAutomation: false,
  agent: false,
  profileLimit: 0,
  requestsPerHour: 0,
  remoteBrowserHours: 0,
};

/** Local profile operations are available on every device. Optional services
 * declare their capabilities explicitly in the authenticated account response. */
export function getEntitlements(
  user: CloudUser | null | undefined,
): Entitlements {
  if (!user) return NONE;
  return { ...NONE, ...user.entitlements, cloudBackup: true, profileLimit: 0 };
}

export function canUseScheduledAutomation(
  user: CloudUser | null | undefined,
): boolean {
  const entitlements = getEntitlements(user);
  return entitlements.active && entitlements.scheduledAutomation;
}

/**
 * Whether the account has the agent rollout flag. Any plan, including free;
 * signed out is never.
 */
export function hasAgentAccess(user: CloudUser | null | undefined): boolean {
  if (!user) return false;
  return getEntitlements(user).agent;
}

/** Agent webhooks and result subscriptions: a rollout flag on top of the agent. */
export function hasAgentIntegrations(
  user: CloudUser | null | undefined,
): boolean {
  if (!user) return false;
  const entitlements = getEntitlements(user);
  return entitlements.agent && entitlements.agentIntegrations === true;
}

export function canUseCookieBot(user: CloudUser | null | undefined): boolean {
  const entitlements = getEntitlements(user);
  return entitlements.active && entitlements.cookieBot;
}

/**
 * Whether this user may drive this desktop from browser.mcdev.su.
 *
 * The bridge itself does not read this, the server decides who may send work,
 * and a cached entitlement that is a refresh cycle out of date must not be what
 * refuses a customer their own machine. This is what the UI reads to explain
 * WHY a connected desktop cannot be driven.
 */
export function canUseRemoteControl(
  user: CloudUser | null | undefined,
): boolean {
  const entitlements = getEntitlements(user);
  return entitlements.active && entitlements.remoteControl;
}

/**
 * Only a team owner sees per-member attribution. An admin can change team
 * settings but the pooled spend is the owner's bill.
 */
export function isTeamOwner(user: CloudUser | null | undefined): boolean {
  return (
    getEntitlements(user).teamCollaboration &&
    user?.teamRole === "owner" &&
    Boolean(user.teamId)
  );
}

/**
 * A team seat that may open the team's profiles and keep what a session
 * changes, but not change the team's profiles, proxies or groups.
 */
export function isTeamLauncher(user: CloudUser | null | undefined): boolean {
  return Boolean(user?.teamId) && user?.teamRole === "launcher";
}

/** Owners and admins read the team's activity log. The cloud checks again. */
export function canViewTeamActivity(
  user: CloudUser | null | undefined,
): boolean {
  return (
    getEntitlements(user).teamCollaboration &&
    Boolean(user?.teamId) &&
    (user?.teamRole === "owner" || user?.teamRole === "admin")
  );
}
