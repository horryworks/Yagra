// SPDX-License-Identifier: AGPL-3.0-only
// What one organization's row on the Meraki page says about its inventory sync (ADR-164).
//
// A `.ts` because Vitest never loads a `.tsx` (`testing.md`), and these functions are judgement,
// not layout: which of three sync columns wins, what a whole-organization read is doing, when a
// device count means anything, and when a button that would be refused is not drawn at all.
//
// Shaped after `netboxStatus.ts::syncSummary` on purpose — the two integrations answer "did the
// last sync work?" from the same three columns, and two vocabularies for one question is how a
// settings area starts reading as several products.

import {
  MERAKI_LISTINGS,
  MERAKI_SYNC_FAILURES,
  type MerakiListing,
  type MerakiOrg,
  type MerakiSyncFailure,
} from '../../types/api';

/** How an organization's last sync should be summarised. */
export type OrgSyncSummary =
  | { kind: 'never' }
  | { kind: 'ok'; at: string }
  | {
      kind: 'failed';
      reason: MerakiSyncFailure;
      /** The last sync that *did* work, if there has been one. A failed sync does not move
       *  `last_sync_at`, so this is what the device counts on the row still describe. */
      lastGoodAt: string | null;
    };

type SyncColumns = Pick<MerakiOrg, 'last_sync_at' | 'last_sync_ok' | 'last_sync_error'>;

/** Reduce the row's three sync columns into one thing to render.
 *
 *  ⚠️ Failure is `last_sync_ok === false`, never `!last_sync_ok`: the column is null until a sync
 *  has run, and a freshly added organization would otherwise read as failing before it has done
 *  anything. Failure is checked first because it can coexist with a `last_sync_at` — the stamp of
 *  an older success — and "Last sync 09:00" over a sync that has been failing since noon is the
 *  reading this exists to prevent. */
export function orgSyncSummary(org: SyncColumns): OrgSyncSummary {
  if (org.last_sync_ok === false) {
    return {
      kind: 'failed',
      // The server only omits the reason for a row it could not read one from.
      reason: org.last_sync_error ?? 'internal',
      lastGoodAt: org.last_sync_at ?? null,
    };
  }
  if (!org.last_sync_at) return { kind: 'never' };
  return { kind: 'ok', at: org.last_sync_at };
}

/** What an organization's whole-organization read is doing (ADR-164 decision 30–32): every MX
 *  network's LAN side read, then the import. It takes minutes, so it is shown while it runs. */
export type OrgFullRead =
  | { kind: 'none' }
  /** Never synced, and the first read — which nobody asks for — has not begun yet. */
  | { kind: 'first' }
  /** "Sync now" asked for one; it starts when the organization's slow collect lane is free. */
  | { kind: 'queued' }
  /** Running: `read` of `networks` networks asked so far (`networks` is 0 for a moment at the
   *  start, and for an organization with no MX at all). */
  | { kind: 'reading'; read: number; networks: number };

/** Reduce an organization's `full_sync` to one thing to render.
 *
 *  `first` needs both switches on: a paused organization, or a deployment whose Meraki polling is
 *  off, is not about to be read, and "waiting for the first read" would be a promise nothing keeps.
 *  A request made before a pause still reads as `queued` — it stands, and runs on resume. */
export function orgFullRead(
  org: Pick<MerakiOrg, 'full_sync' | 'last_sync_at' | 'last_sync_ok' | 'enabled'>,
  pollingOn: boolean,
): OrgFullRead {
  const read = org.full_sync;
  if (read?.started_at) {
    return { kind: 'reading', read: read.read ?? 0, networks: read.networks ?? 0 };
  }
  if (read?.requested_at) return { kind: 'queued' };
  // `=== false`, not `!`: null means "has not run", which is exactly the case this is about.
  if (!org.last_sync_at && org.last_sync_ok !== false && org.enabled && pollingOn) {
    return { kind: 'first' };
  }
  return { kind: 'none' };
}

/** Whether the row's device counts describe anything yet.
 *
 *  Before the first successful sync every count is zero, and "0 of 0 devices monitored" reads as a
 *  finding — an empty organization — rather than as "not looked at yet". After one, the counts
 *  stay meaningful through any number of failures, because a failed sync writes nothing. */
export function orgHasInventory(org: Pick<MerakiOrg, 'last_sync_at'>): boolean {
  return Boolean(org.last_sync_at);
}

/** One collect tier the Dashboard API is not answering, as the row words it. */
export interface CollectFailureLine {
  tier: string;
  reason: MerakiSyncFailure;
  /** Whether this is the tier a device's up/down state rides on. While it fails, the
   *  organization's nodes keep the last state they had, and after three failures in a row one
   *  alert is raised about the organization. The other tiers failing costs readings only. */
  stalesNodes: boolean;
  /** Which of the tier's reads failed while the others answered (ADR-164 decision 25), when the server
   *  said and this bundle knows the token. `null` reads as "the tier's collect". */
  listing: MerakiListing | null;
  /** Not a failure: the read answered and ended before its last page (ADR-164 decision 45), so
   *  only the devices past that point keep their old reading. */
  cutShort: boolean;
}

/** Which of an organization's collects are failing, the one that matters first (ADR-164 decision 18).
 *
 *  Separate from {@link orgSyncSummary} on purpose: that is the inventory *sync* — this server
 *  asking what the organization holds. A *collect* is a poller asking how the devices are, by
 *  another route, and either can fail while the other works. A reason this bundle has never
 *  heard of reads as `internal`, the way the server reads one — never as "not failing". */
export function orgCollectFailures(
  org: Pick<MerakiOrg, 'collect_failures'>,
): CollectFailureLine[] {
  const known = new Set<string>(MERAKI_SYNC_FAILURES);
  const listings = new Set<string>(MERAKI_LISTINGS);
  return [...(org.collect_failures ?? [])]
    .map((f) => ({
      tier: f.tier,
      reason: (known.has(f.reason) ? f.reason : 'internal') as MerakiSyncFailure,
      stalesNodes: f.tier === 'availability' && !f.cut_short,
      listing: f.listing && listings.has(f.listing) ? (f.listing as MerakiListing) : null,
      cutShort: f.cut_short ?? false,
    }))
    .sort((a, b) => Number(b.stalesNodes) - Number(a.stalesNodes));
}

/** Which sentence under `meraki.sync` says it. */
export function collectLineKey(
  line: Pick<CollectFailureLine, 'stalesNodes' | 'cutShort'>,
): 'cutShort' | 'collectFailing' | 'tierFailing' {
  if (line.cutShort) return 'cutShort';
  return line.stalesNodes ? 'collectFailing' : 'tierFailing';
}

/** The Meraki integration's own page. */
export const MERAKI_PAGE_PATH = '/settings/integrations/meraki';

/** One organization's page: its devices and how new ones are imported (ADR-164 Inc.4/5).
 *
 *  One spelling, because three places need it — the row's name, the row's "Devices" button, and
 *  the page's own way back — and a path typed three times is a link that breaks in one of them.
 *  The id is the organization's Yagra uuid (`MerakiOrg.id`), never Meraki's `org_id`: the uuid is
 *  what every `/meraki/orgs/{id}/…` endpoint the page calls is keyed by. */
export function merakiOrgPath(orgUuid: string): string {
  return `${MERAKI_PAGE_PATH}/${encodeURIComponent(orgUuid)}`;
}

/** Whether "Sync now" is drawn for this organization.
 *
 *  Both switches make the server refuse the request (409), and a button that can only be refused
 *  is a control the operator cannot use — which this UI does not draw (ADR-056). The permission
 *  half of that rule stays with the caller's `useCan('manage_config')`; this is the state half. */
export function canSyncNow(org: Pick<MerakiOrg, 'enabled'>, pollingOn: boolean): boolean {
  return pollingOn && org.enabled;
}
