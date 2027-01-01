// SPDX-License-Identifier: AGPL-3.0-only
// Discovery (Nodes ▸ Discovery). Sweep a subnet for live + SNMP-speaking devices, review the
// candidates (classified into a suggested profile from sysDescr), and import the chosen ones as
// nodes. The sweep runs on the poller (raw-socket ICMP); core correlates results by scan id.
// Stored credentials (v2c/v3) are selectable as scan candidates; the one that answers is
// preselected on the row so import binds it automatically.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { Trans, useTranslation } from 'react-i18next';
import { api, ApiError, errMsg } from '../services/api';
import { useCan, useScope } from '../store';
import { usePrefsStore } from '../prefs';
import type {
  CredentialSummary,
  DiscoveredEndpoint,
  DiscoveredEndpointPage,
  DiscoveryCandidate,
  DiscoveryScan,
  DiscoveryScanSummary,
  NodeGroup,
  PoolOption,
  ProfileSummary,
} from '../types/api';
import {
  canRequestStop,
  initialCredentialIds,
  initialPool,
  initialTargetSpec,
  isScanInFlight,
  MAX_POLL_FAILURES,
  mergeScanIntoList,
  POLL_INTERVAL_MS,
  poolIsUnrouted,
  SCAN_STATE_SPECS,
  scanState,
  selectInitialScan,
  shouldPollScan,
  statusFor,
} from './discoveryScans';
import { expandTargets } from '../lib/cidr';
import {
  destinationLabel,
  importMessage,
  mergePreview,
  previewBatch,
  type RowDestination,
} from './importFiling';
import { GroupPicker } from '../components/ui/GroupPicker';
import { EndpointDestination } from '../components/discovery/EndpointDestination';
import { groupOptions } from '../lib/nodeTree';
import {
  defaultChecked,
  hostCount,
  prefixRows,
  retickForLimit,
  siteTargetOptions,
  specFor,
  sumHosts,
  SWEEP_LIMIT,
  typedTargets,
} from './siteTargets';
import { sweepLimitOf } from './neighborSettings';
import { PageHeader } from '../components/ui/PageHeader';
import { Card } from '../components/ui/Card';
import { Inline, Page } from '../components/ui/Page';
import { Callout, Disclosure } from '../components/ui/Section';
import { PermissionHint } from '../components/ui/PermissionHint';
import { ScreenLink } from '../components/ui/ScreenLink';
import { Button } from '../components/ui/Button';
import { Field, TextInput, TextArea, Select, FieldError } from '../components/ui/Field';
import { CheckField, FieldGroup, Fields } from '../components/ui/FormLayout';
import { Segmented } from '../components/ui/Segmented';
import { settingsForcedOpen, settingsSummary } from './discoveryScanSettings';
import { Badge } from '../components/ui/Badge';
import { CredentialPicker } from '../components/ui/CredentialPicker';
import { EndpointSetupCell } from '../components/discovery/EndpointSetupCell';
import { SameDeviceNote } from '../components/discovery/SameDeviceNote';
import { useEndpointSetup } from '../lib/useEndpointSetup';
import { EntityName } from '../components/ui/EntityName';
import { useEntityNames } from '../components/ui/entityNames';
import {
  coverageOf,
  appendEndpointPage,
  ENDPOINT_PAGE_SIZE,
  isSenderOnly,
  withoutImported,
  isUnmonitored,
  portName,
  sourcesOf,
  DISCOVERY_TABS,
  DEFAULT_SETUP_DESTINATION,
  type SetupDestination,
} from './discoveredEndpoints';
import { Tabs } from '../components/ui/Tabs';
import { useEnumParam } from '../lib/useEnumParam';
import {
  existingByAddress,
  importableCandidates,
  sameDeviceBadgeKey,
  sameDeviceByAddress,
  sameDeviceTone,
  selectedForImport,
} from './discoveryExisting';
import {
  candidateColumns,
  candidateLabels,
  endpointColumns,
  endpointLabels,
  CANDIDATE_FILTER_PREFIX,
  ENDPOINT_FILTER_PREFIX,
} from './discoveryFilters';
import { ListToolbar } from '../components/ui/ListToolbar';
import { serverToolbarFilters } from '../lib/listToolbar';
import { FilterHeaderCell } from '../components/ui/HeaderFilter';
import { useFilterParams } from '../lib/useFilterParams';
import { facetCounts } from '../lib/filterCounts';
import { buildPredicate } from '../lib/filterPredicate';
import { isCliCredentialKind, isSnmpCredentialKind } from '../lib/credentialKinds';
import { ConfigBackupSwitchOnModal } from './ConfigBackupSwitchOnModal';
import { loginsEmptyText } from '../components/NodeDetail/configBackupForm';
import { LoginPicker } from '../components/NodeDetail/LoginPicker';
import type { LoginPick } from '../components/NodeDetail/loginPicks';
import {
  backupReady,
  hasBackupModel,
  hasSaveModel,
  importBackupOf,
  mayTryLogins,
  rememberedLogins,
  toRemember,
  sysDescrToSend,
} from './discoveryBackup';
import { nodeHref } from '../lib/entityHref';
import { CheckList } from '../components/ui/CheckList';
import { SelectAllBox } from '../components/ui/SelectAllBox';
import { rowPressClass, useRowPress } from '../components/ui/useRowPress';
import { ArrowRightIcon, CheckIcon } from '../components/ui/icons';
import './DiscoveryPage.css';

/** A stable empty list, so `candidates` keeps its identity between renders when there is no scan
 *  on screen. `?? []` would mint a new array every render and re-run the effect that seeds the
 *  per-row form state on each one. */
const NO_CANDIDATES: DiscoveryCandidate[] = [];

/** The destination picker's "let the rule decide" value.
 *
 * ⚠️ It cannot be `''` — that is a real destination (the tree root), and a `<select>` has no way to
 * carry `undefined`. A sentinel that could never be a folder id keeps the two apart.
 *
 * WARNING: plain ASCII on purpose. The first version used a leading NUL, which survived tsc,
 * the unit suite and the production build without complaint - a control value nothing can see
 * is exactly the kind that breaks somewhere it cannot be traced back from. */
const FOLLOW_RULE = '__follow_rule__';

interface RowState {
  selected: boolean;
  name: string;
  profile_id: string;
  credential_id: string;
  vendor: string;
  model: string;
  /** The folder the operator picked for this one device (ADR-131 decision 11).
   *
   *  `undefined` means "follow the rule" — the IP-range match, or the sweep's folder. An empty
   *  string is a **choice**, not an absence: it means the tree root. Those two must stay
   *  distinguishable, or a row deliberately sent to the root would silently follow the rule
   *  instead. */
  group_id?: string;
}

export function DiscoveryPage() {
  const { t } = useTranslation('monitoring');
  const canConfig = useCan('manage_config');
  const [searchParams, setSearchParams] = useSearchParams();
  // Two views, one page (ADR-179 decision 9). The sweep form is the default, so a bare URL — and every
  // link made before the tabs existed — opens where it always did.
  const [tab, setTab] = useEnumParam('tab', DISCOVERY_TABS, 'scan');
  // The unregistered list is read here, not inside its tab: the tab's label carries the count, so
  // it has to be known while the sweep tab is the one on screen.
  const [endpointPage, setEndpointPage] = useState<DiscoveredEndpointPage | null>(null);
  const loadEndpoints = useCallback(() => {
    api
      .listDiscoveredEndpoints({ limit: ENDPOINT_PAGE_SIZE })
      .then(setEndpointPage)
      .catch(() => undefined);
  }, []);
  // The next page after the rows already on screen (ADR-179 Inc.6). Keyset, so a row that moves
  // while the list is read is not skipped twice or shown twice (`appendEndpointPage`).
  const [endpointMoreBusy, setEndpointMoreBusy] = useState(false);
  const loadMoreEndpoints = useCallback(() => {
    const next = endpointPage?.next;
    if (!next) return;
    setEndpointMoreBusy(true);
    api
      .listDiscoveredEndpoints({ limit: ENDPOINT_PAGE_SIZE, beforeLastSeen: next.last_seen, beforeId: next.id })
      .then((page) => setEndpointPage((prev) => appendEndpointPage(prev, page)))
      .catch(() => undefined)
      .finally(() => setEndpointMoreBusy(false));
  }, [endpointPage]);
  const endpointImported = useCallback(
    (id: string) => setEndpointPage((prev) => (prev ? withoutImported(prev, id) : prev)),
    [],
  );
  useEffect(() => {
    loadEndpoints();
  }, [loadEndpoints]);
  /** The last sweep this browser started (ADR-134), read once. A ref, not a subscription: these
   *  values seed form fields, and re-reading them after `startScan` writes would reset the form
   *  under the operator while their own sweep was still running. */
  const memory = useRef(usePrefsStore.getState().discoveryScan);
  const rememberScan = usePrefsStore((s) => s.setDiscoveryScan);
  const [targetSpec, setTargetSpec] = useState(() => initialTargetSpec(memory.current));
  const [selectedCredIds, setSelectedCredIds] = useState<string[]>([]);
  const [scanId, setScanId] = useState<string | null>(null);
  const [status, setStatus] = useState<DiscoveryScan | null>(null);
  const [scans, setScans] = useState<DiscoveryScanSummary[]>([]);
  const [pools, setPools] = useState<PoolOption[]>([]);
  const [pool, setPool] = useState<string | null>(null);
  /** Folders that carry IP prefixes, offered as a one-click way to fill the target field
   *  (ADR-100 decision 10). Empty on a deployment with no NetBox, which is why the whole control
   *  disappears rather than showing an empty dropdown. */
  const [siteOptions, setSiteOptions] = useState<ReturnType<typeof siteTargetOptions>>([]);
  /** The folder whose ranges are being swept, or `''` for the free-text field.
   *
   *  🚨 **This is a mode, not a convenience.** With a site chosen the ticked ranges *are* the
   *  target and the text field is not drawn; with none, the text field is. Two controls editing
   *  one target is the coexistence `ui-conventions.md` removes wherever it finds it, and here it
   *  would be worse than usual: the operator would have no way to tell which one the Scan button
   *  was about to read. */
  const [siteId, setSiteId] = useState<string>('');
  /** The folder list has answered, so `siteId` is the page's answer about `?group=` (ADR-244). */
  const [groupsReady, setGroupsReady] = useState(false);
  /** Which of the chosen site's ranges are ticked. Keyed by the CIDR itself, so a folder whose
   *  prefixes change under us drops the stale ticks rather than sweeping them (`specFor`). */
  const [checkedPrefixes, setCheckedPrefixes] = useState<Set<string>>(() => new Set());
  /** Try SNMP on addresses that did not answer ping (ADR-068 Inc.3). Off by default: on a /24 the
   *  unassigned addresses are the overwhelming majority, and asking each of them for its identity
   *  is where a sweep's minutes went. Kept as a choice because a firewall that filters ICMP and
   *  answers SNMP is a real device this would otherwise never find. */
  const [snmpWhenUnreachable, setSnmpWhenUnreachable] = useState(
    memory.current?.snmpWhenUnreachable ?? false,
  );
  /** File each device into the folder whose IP range contains its address (ADR-131).
   *
   *  **On by default** (decision 11): where a folder carries a range, that range is the best answer
   *  anyone has to "where does this device belong", and the row picker beside it makes disagreeing
   *  a single click. ⚠️ The *API* still defaults this off — `file_by_prefix` is
   *  `#[serde(default)]`, so an N-1 client's body means exactly what it always did. The default
   *  that changed is the one an operator sees, which is a UI decision and belongs here.
   *
   *  Turned on only once the folder list has arrived: the checkbox is not drawn until some folder
   *  carries a range, and switching it on before that would flip a control under the operator. */
  const [fileByPrefix, setFileByPrefix] = useState(true);
  /** Every folder, for the per-row destination picker. `siteOptions` is the subset carrying a
   *  range and cannot serve here — an override is precisely the case where the operator wants a
   *  folder the ranges do not name. */
  const [groups, setGroups] = useState<NodeGroup[]>([]);
  /** The server's answer per candidate address — which folder's range claims it, or neither.
   *  Accumulated rather than refetched: a sweep streams, so re-previewing the whole set on every
   *  2s poll would fire a `ManageConfig` request every two seconds for the length of the scan. */
  const [destinations, setDestinations] = useState<Map<string, RowDestination>>(() => new Map());
  /** Whether any folder this caller can see carries a range at all — the server's own answer,
   *  used for the per-row wording so "nothing matched" is never shown for "nothing to match
   *  against" (the distinction `moveByPrefix.ts::emptyReason` exists for). */
  const [anyPrefixes, setAnyPrefixes] = useState(true);
  /** The operator pressed Scan and the first status has not landed. Drives polling on its own —
   *  see `shouldPollScan` for why this cannot be derived from what the server currently says. */
  const [justStarted, setJustStarted] = useState(false);
  const [failures, setFailures] = useState(0);
  /** The selected scan is one this core has no record of (restarted, or it aged out). */
  const [unknownScan, setUnknownScan] = useState(false);
  /** Whether the shown scan was picked up on arrival rather than started here. */
  const [reattached, setReattached] = useState(false);
  /** What the last stop request was told about this fleet's ability to honour it. */
  const [stopOutcome, setStopOutcome] = useState<'requested' | 'unsupported' | null>(null);
  const [stopError, setStopError] = useState<string | null>(null);
  const [rowState, setRowState] = useState<Record<string, RowState>>({});
  /** An import is on its way. The button used to stay live, so a double click sent the batch twice —
   *  which the server now answers by skipping the second, but a second request is still wrong. */
  const [importing, setImporting] = useState(false);
  // Config backup beside the import (ADR-224 Inc.3). Off on every visit: it sends logins to
  // devices. Only the logins picked are remembered; `null` until one is touched here.
  const canCreds = useCan('manage_credentials');
  const canBackup = useScope() === 'All' && canConfig && canCreds;
  const [backupOn, setBackupOn] = useState(false);
  // Automatic save with it (ADR-222 Inc.13). Off on every visit too: it writes to devices.
  const canAutoSave = useCan('save_device_config') && canBackup;
  const [autoSaveOn, setAutoSaveOn] = useState(false);
  const [credsRead, setCredsRead] = useState<'loading' | 'done' | 'failed'>('loading');
  const [backupPicked, setBackupPicked] = useState<LoginPick[] | null>(null);
  const rememberedBackupLogins = usePrefsStore((s) => s.discoveryBackupLogins);
  const rememberedBackupOnly = usePrefsStore((s) => s.discoveryBackupProtocols);
  // The nodes just created that no model is known for, and whether their dialog is open.
  const [unmodelled, setUnmodelled] = useState<string[]>([]);
  const [pickingModels, setPickingModels] = useState(false);
  const [importNote, setImportNote] = useState<string | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  const [profiles, setProfiles] = useState<ProfileSummary[]>([]);
  /** The deployment's sweep limit (ADR-219); the shipped default until the settings answer. */
  const [sweepLimit, setSweepLimit] = useState(SWEEP_LIMIT);
  const [creds, setCreds] = useState<CredentialSummary[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  // Client-side: a sweep's result set is bounded by the range an operator typed in (ui-conventions).
  const candCols = useMemo(() => candidateColumns(t), [t]);
  const candLabels = useMemo(() => candidateLabels(t), [t]);
  // In the URL under `candidates.` (ADR-153): the page also owns `?scan=` and the seen-endpoints
  // table below owns `endpoints.`, so each table carries its own prefix.
  const { filters, setFilters } = useFilterParams(candCols, CANDIDATE_FILTER_PREFIX);
  /** The `?scan=` present when the page was opened. Held in a ref because the URL is rewritten from
   *  `scanId` below, so reading the live value during the reattach would race with our own write. */
  const arrivedWith = useRef(searchParams.get('scan'));
  /** The `?group=` the node tree's "Run discovery" sent us here with, read once for the same
   *  reason `arrivedWith` is: the URL is rewritten below and reading it live would race. */
  const arrivedWithGroup = useRef(searchParams.get('group'));

  /** The status the page may act on, and the candidates that come with it.
   *
   *  🚨 `status` holds the last reply from *any* scan; `shown` is the part of it that is about the
   *  one on screen. Three separate guards used to keep those in step by hand — and each was added
   *  after the same defect was found again on a real deployment. `statusFor` is the one answer they
   *  collapse into; everything below reads `shown`, never `status`. */
  const shown = statusFor(scanId, status);
  const candidates = shown?.candidates ?? NO_CANDIDATES;
  /** The candidates a device node already stands at, as the server answered with this scan
   *  (ADR-139). Read from `shown` like everything else, so it cannot describe another sweep. */
  const existing = useMemo(() => existingByAddress(shown?.existing), [shown]);
  const sameDevice = useMemo(() => sameDeviceByAddress(shown?.same_device), [shown]);

  /** Point the page at a scan — or at none — and clear everything that described the last one.
   *
   *  🚨 There were two of these and they had **already** drifted: `startScan` cleared thirteen
   *  pieces of state and the sweep-row click cleared nine, leaving `note`, `error` and both import
   *  messages behind. Picking another sweep out of Recent sweeps therefore showed the previous
   *  one's "Scan complete: 8 devices" above the new one's results. A second copy of a field list
   *  always drifts — it is why `ui-conventions.md` says a dialog's reset is unmounting it rather
   *  than a `resetFooForm()` that enumerates the fields. This is the one copy.
   *
   *  ⚠️ `reattached` is deliberately **not** here: it is the single thing that genuinely differs
   *  between the callers (arrived at one vs. started one), so each says it for itself. */
  const selectScan = useCallback((id: string | null) => {
    setScanId(id);
    setStatus(null);
    setRowState({});
    setFailures(0);
    setJustStarted(false);
    setUnknownScan(false);
    setStopOutcome(null);
    setStopError(null);
    setNote(null);
    setError(null);
    setImportNote(null);
    setImportError(null);
    setUnmodelled([]);
  }, []);

  useEffect(() => {
    api
      .getNeighborSettings()
      .then((cfg) => setSweepLimit(sweepLimitOf(cfg)))
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    api.listProfiles().then(setProfiles).catch(() => undefined);
    api
      .listCredentials()
      .then((list) => {
        setCreds(list);
        // The credentials the last sweep tried, narrowed to ones that still exist — falling back to
        // every SNMP credential, which is both the long-standing default and the only safe answer
        // when the memory has been emptied by deletions (`initialCredentialIds` says why).
        setSelectedCredIds(initialCredentialIds(memory.current, list));
        setCredsRead('done');
      })
      .catch(() => setCredsRead('failed'));
    // Which site sweeps from here. A read failure degrades to "no sites offered", never to a
    // blocked page — the sweep still works, it just goes wherever it used to go.
    api
      .listPools()
      .then((r) => {
        setPools(r.pools);
        setPool(initialPool(memory.current, r.pools));
      })
      .catch(() => undefined);
    // The site picker's options, and the deep link the node tree's context menu uses.
    //
    // ⚠️ `?group=` is read **once, here**. It is written back only by the one URL effect below,
    // from `siteId`, once `groupsReady` says this list has answered.
    api
      .listNodeGroups()
      .then((groups) => {
        const options = siteTargetOptions(groups);
        setSiteOptions(options);
        setGroups(groups);
        const wanted = arrivedWithGroup.current;
        const picked = wanted ? options.find((o) => o.id === wanted) : undefined;
        if (picked) {
          setSiteId(picked.id);
          setCheckedPrefixes(defaultChecked(prefixRows(picked.prefixes)));
        }
        setGroupsReady(true);
      })
      .catch(() => undefined);
  }, []);

  // Reattach on arrival (ADR-068). This is the whole point of the increment: the scan id used to
  // live only in this component's state, so leaving the page abandoned a sweep the poller was still
  // running. ⚠️ Nothing automated covers this effect — Vitest executes no `.tsx` and the browser
  // walk opens each screen once, so "navigate away and come back" is checked by hand.
  useEffect(() => {
    api
      .listDiscoveryScans()
      .then((rows) => {
        setScans(rows);
        const pick = selectInitialScan(rows, arrivedWith.current);
        if (!pick) return;
        selectScan(pick);
        setReattached(true);
      })
      .catch(() => undefined);
  }, [selectScan]);

  // The one place the URL is written. Two handlers each calling `setSearchParams` would have the
  // second silently undo the first, because both act on the params they captured at render.
  //
  // It owns `?group=` too (ADR-244): the chosen site, or nothing for an IP range. The shell
  // remembers each screen's last URL (ADR-134), so a `?group=` left behind after switching to
  // IP range brought the operator back to Site. Not written until the folders have loaded, so the
  // deep link is not dropped in the moment before it can be resolved.
  useEffect(() => {
    const group = groupsReady ? siteId || null : searchParams.get('group');
    if (
      (searchParams.get('scan') ?? null) === scanId &&
      (searchParams.get('group') ?? null) === group
    )
      return;
    const next = new URLSearchParams(searchParams);
    if (scanId) next.set('scan', scanId);
    else next.delete('scan');
    if (group) next.set('group', group);
    else next.delete('group');
    setSearchParams(next, { replace: true });
  }, [scanId, siteId, groupsReady, searchParams, setSearchParams]);

  const snmpCreds = creds.filter((c) => isSnmpCredentialKind(c.kind));
  const cliLogins = creds.filter((c) => isCliCredentialKind(c.kind));
  const backupLogins = backupPicked ?? rememberedLogins(rememberedBackupLogins, rememberedBackupOnly, cliLogins);
  const backingUp = canBackup && backupOn;
  const profilesById = useMemo(() => new Map(profiles.map((p) => [p.id, p])), [profiles]);

  /** The chosen site's ranges, as rows with their address counts and their reasons. */
  const siteRows = useMemo(
    () => prefixRows(siteOptions.find((o) => o.id === siteId)?.prefixes ?? [], sweepLimit),
    [siteOptions, siteId, sweepLimit],
  );

  // A site picked before the deployment's limit arrived was ticked against the shipped default;
  // carry the ticks over to the real limit rather than leave a now-sweepable range unticked.
  const tickedAtLimit = useRef(sweepLimit);
  useEffect(() => {
    const before = tickedAtLimit.current;
    tickedAtLimit.current = sweepLimit;
    if (before === sweepLimit) return;
    const picked = siteOptions.find((o) => o.id === siteId);
    if (!picked) return;
    setCheckedPrefixes((c) =>
      retickForLimit(c, prefixRows(picked.prefixes, before), prefixRows(picked.prefixes, sweepLimit)),
    );
    // Only a change of limit re-ticks; a change of site is `pickSite`'s.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sweepLimit]);

  /** What the Scan button will actually send — the ticked ranges, or the typed spec. One
   *  expression, so the button, the count and the request cannot read different things. */
  const effectiveSpec = siteId ? specFor(siteRows, checkedPrefixes) : targetSpec;

  /** How many addresses that covers, or `null` when it will not run as it stands.
   *
   *  🚨 On screen at all times, not only after a failure. Three ordinary /24s come to 762
   *  addresses (measured on the lab), and a site's /20 is 4094 against the default 4096 limit, so the ceiling
   *  is reached by ordinary use — and past it `expandTargets` returns an empty list, which makes pressing Scan look like
   *  it did nothing. */
  const exactCount = useMemo(
    () => hostCount(effectiveSpec, sweepLimit),
    [effectiveSpec, sweepLimit],
  );

  /** The ticked total, which unlike `exactCount` still answers past the limit. Shown when the
   *  exact count cannot answer, so an over-large selection reads as "1,524 — too many" rather than
   *  as nothing at all. It does not de-duplicate; `exactCount` does, and wins whenever it can. */
  const tickedTotal = sumHosts(siteRows, checkedPrefixes);
  const shownCount = exactCount ?? (siteId ? tickedTotal : null);
  const overLimit = exactCount === null && tickedTotal > sweepLimit;
  /** The free-text field's live line — its count, or its format error (ADR-200 Inc.11). */
  const typed = useMemo(() => typedTargets(targetSpec, sweepLimit), [targetSpec, sweepLimit]);

  /** The last site chosen, so switching to IP range and back returns to it (ADR-244). */
  const lastSite = useRef('');
  /** The IP range | Site toggle (ADR-244 decision 1). Site reopens the last site, or the first. */
  const chooseTarget = (site: boolean) => {
    if (!site) {
      if (siteId) lastSite.current = siteId;
      pickSite('');
      return;
    }
    const back = siteOptions.find((o) => o.id === lastSite.current) ?? siteOptions[0];
    if (back) pickSite(back.id);
  };
  /** Whether the operator opened the folded settings (ADR-244 decision 3). */
  const [howOpen, setHowOpen] = useState(false);

  /** Choose a site — or leave it, which brings the free-text field back. */
  const pickSite = (id: string) => {
    setSiteId(id);
    const picked = siteOptions.find((o) => o.id === id);
    // Everything sweepable, ticked. The alternative — nothing ticked — makes the common case
    // ("sweep this site") three clicks and reads as though the site had no ranges.
    setCheckedPrefixes(
      picked ? defaultChecked(prefixRows(picked.prefixes, sweepLimit)) : new Set(),
    );
  };

  // Seed per-row form state when new candidates arrive. The suggested profile is resolved
  // server-side (by sysObjectID/sysDescr → classification rules) and arrives as an id, so we
  // pre-select it directly — robust to profile renames. The matched credential is preselected
  // too, so import binds the working secret automatically.
  const seedRows = useCallback((list: DiscoveryCandidate[]) => {
    setRowState((cur) => {
      // ⚠️ Returning `cur` unchanged when nothing was added is what lets React skip the render.
      // This runs on every poll, and always handing back a fresh object re-rendered the whole
      // candidate table twice a second for a sweep that had found nothing new since the last one.
      let next: Record<string, RowState> | null = null;
      for (const c of list) {
        if (cur[c.address]) continue;
        next ??= { ...cur };
        next[c.address] = {
          selected: false,
          name: c.sysname?.trim() || c.address,
          profile_id: c.suggested_profile_id ?? '',
          credential_id: c.matched_credential_id ?? '',
          vendor: c.vendor ?? '',
          model: c.model ?? '',
          // Deliberately absent rather than pre-filled: the row follows the rule until the
          // operator overrides it, and seeding it here would make every row read as chosen.
          group_id: undefined,
        };
      }
      return next ?? cur;
    });
  }, []);

  // Driven by what is on screen rather than called from inside the poll's callback — a reply about
  // a scan the page had already left used to seed rows for that scan's addresses.
  useEffect(() => {
    seedRows(candidates);
  }, [candidates, seedRows]);

  // The progress line, likewise derived. It was written from the poll's `.then`, which is how a
  // finished scan's "Scan complete" could end up describing a sweep that had only just begun.
  useEffect(() => {
    if (!shown) return;
    if (scanState(shown.state) === 'queued') {
      // The state exists to be said out loud. Without this the main card reads `0/254 probed` — the
      // same thing it says for a sweep that is running and finding nothing — and the distinction
      // would live only in the Recent sweeps badge, which is not where the operator is looking.
      setNote(t('discovery.scans.queuedNote'));
      return;
    }
    if (!isScanInFlight(shown.state)) {
      setNote(t('discovery.msg.scanComplete', { count: shown.candidates.length }));
      return;
    }
    const at = shown.scanning ? t('discovery.msg.nowAt', { addr: shown.scanning }) : '';
    setNote(t('discovery.msg.scanningProgress', { probed: shown.probed, total: shown.total }) + at);
  }, [shown, t]);

  const startScan = () => {
    // Validate before clearing anything. A range that does not parse started nothing, so nothing
    // that describes the previous sweep should disappear — the operator gets an error line above
    // results that are still theirs.
    const targets = expandTargets(effectiveSpec, sweepLimit);
    if (targets.length === 0) {
      // Two ways to get here and they need different sentences: a site with nothing usable ticked,
      // and a typed spec that does not parse. The typed one's message names the syntax; saying
      // that to someone who just unticked three checkboxes would be nonsense.
      // A typed spec that does not parse already shows the format error under the field, so the
      // line here would be its second copy.
      setError(
        siteId
          ? t('discovery.site.err.nothingTicked')
          : typed.kind === 'invalid'
            ? null
            : t('discovery.err.badTargets', { max: sweepLimit }),
      );
      return;
    }
    // Remember this sweep's settings for the next visit (ADR-134 decision 5). **After the validation
    // above and once per scan** — a spec that does not parse started nothing and must not become
    // the next person's starting point, and writing per keystroke would make a preference out of
    // every half-typed range. `targetSpec` rather than `effectiveSpec`: in site mode the ticked
    // ranges *are* the target, and a folder's prefixes are not this browser's to remember.
    rememberScan({
      targetSpec,
      credentialIds: selectedCredIds,
      pool,
      snmpWhenUnreachable,
    });
    // 🚨 Selecting *nothing* is load-bearing, not tidiness. The new scan has no id until the
    // server answers, and this used to leave the previous scan selected across that window — so the
    // page fired one more read of the old scan, whose reply cleared `justStarted` and installed a
    // `done` status before the new id existed. With no scan selected there is nothing to read.
    selectScan(null);
    setReattached(false);
    // After the reset, and before the request: polling is driven by the act of starting, so that a
    // slow or momentarily unanswerable server cannot leave the page silent (`shouldPollScan`).
    setJustStarted(true);
    api
      // `pool` decides which site sweeps. Omitted means "any poller", which is what this screen
      // always did and is still a legitimate choice — just no longer an invisible one.
      .startDiscoveryScan({
        targets,
        credential_ids: selectedCredIds,
        ...(pool ? { pool } : {}),
        snmp_when_unreachable: snmpWhenUnreachable,
      })
      .then(({ scan_id }) => {
        setScanId(scan_id);
        // Superseded by the derived progress line as soon as the first status lands; until then it
        // is the only thing on screen saying the sweep was accepted.
        setNote(t('discovery.msg.scanningCount', { count: targets.length }));
        api.listDiscoveryScans().then(setScans).catch(() => undefined);
      })
      .catch((e: unknown) => {
        setJustStarted(false);
        setError(errMsg(e, t('discovery.err.startScan')));
      });
  };

  /** Read the selected scan once.
   *
   *  `alive` is the calling effect's own liveness. A reply that lands after the page has moved on
   *  must neither write state nor schedule the next read — and it is the effect, not this function,
   *  that knows whether it is still the current one. Nothing here filters by scan id any more:
   *  `statusFor` makes a reply about the wrong scan harmless wherever it is read. */
  const poll = useCallback(
    (id: string, alive: () => boolean) =>
      api
        .getDiscoveryScan(id)
        .then((s) => {
          if (!alive()) return;
          setStatus(s);
          setUnknownScan(false);
          setFailures(0);
          setJustStarted(false);
          // Keep the row in Recent sweeps in step with the progress line. Only the status is
          // polled, so without this the row froze at whatever the one-off list fetch returned —
          // "Running · 0/254 probed · 0 devices" above a table listing the devices it had found.
          setScans((prev) => mergeScanIntoList(prev, s));
        })
        .catch((e: unknown) => {
          if (!alive()) return;
          setFailures((n) => n + 1);
          // A 404 is the specific, expected failure: this core restarted (or the scan aged out)
          // while a poller may still be sweeping. It gets its own message rather than being
          // swallowed — the page used to eat it and sit on a frozen progress line forever.
          if (e instanceof ApiError && e.status === 404) {
            setUnknownScan(true);
            setJustStarted(false);
            setNote(null);
          }
        }),
    [],
  );

  const polling = shouldPollScan({ status: shown, justStarted, failures });

  useEffect(() => {
    if (!scanId || !polling) return;
    // ⚠️ A self-scheduling timeout, **not** `setInterval`. An interval fires on the clock whether
    // or not the previous read came back, so on a slow link reads stack up and the last one to
    // *arrive* wins — which makes the progress line go backwards on screen even though the server's
    // `probed` only ever increases. Chaining keeps exactly one read outstanding and makes the 2s a
    // gap between reads rather than a promise about their rate.
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = () => {
      void poll(scanId, () => live).then(() => {
        if (live) timer = setTimeout(tick, POLL_INTERVAL_MS);
      });
    };
    tick();
    return () => {
      live = false;
      if (timer) clearTimeout(timer);
    };
    // `status` is deliberately not a dependency: it changes on every tick, and re-running this
    // would abandon the chain and start a fresh one each time. `polling` is its boolean
    // distillation, and only changes when the answer does.
  }, [scanId, polling, poll]);

  /** The scan on screen is still producing results. */
  const inFlight = shown ? isScanInFlight(shown.state) : justStarted;
  const unroutedPool = poolIsUnrouted(pools, pool);
  // ADR-244 decision 4: a pool with no live poller opens the folded settings once, so the line
  // saying so is seen. Opened through state rather than forced through the prop, so the operator
  // can still close it after reading.
  useEffect(() => {
    if (settingsForcedOpen(unroutedPool)) setHowOpen(true);
  }, [unroutedPool]);

  const requestStop = () => {
    if (!scanId) return;
    setStopError(null);
    api
      .cancelDiscoveryScan(scanId)
      .then((r) => {
        // Optimistic, and only as far as the truth goes: the request is a fact, the stop is not.
        // The authoritative answer arrives on the next poll as the scan's own state.
        // ⚠️ Patch only a status that is about the scan just cancelled — `status` holds the last
        // reply from any of them, and `statusFor` is what makes that safe everywhere else.
        setStatus((cur) => (cur && cur.scan_id === scanId ? { ...cur, state: 'cancelling' } : cur));
        setStopOutcome(r.poller_supports_cancel ? 'requested' : 'unsupported');
      })
      .catch((e: unknown) => setStopError(errMsg(e, t('discovery.scans.stopErr'))));
  };

  const shownCandidates = candidates.filter(buildPredicate(candCols, filters, Date.now()));
  const candCounts = Object.fromEntries(
    candCols
      .filter((c) => c.filter.kind === 'enum')
      .map((c) => [c.key, facetCounts(candidates, candCols, filters, c.key, Date.now())]),
  );
  const candBind = {
    columns: candCols,
    filters,
    onChange: setFilters,
    counts: candCounts,
    labels: candLabels,
  };

  const patchRow = (addr: string, patch: Partial<RowState>) =>
    setRowState((cur) => ({ ...cur, [addr]: { ...cur[addr], ...patch } }));

  // The header's "select all" (ADR-256): the candidates the filters leave on screen that can be
  // ticked — an address already in the tree cannot.
  const tickable = shownCandidates
    .filter((c) => rowState[c.address] && !existing.has(c.address))
    .map((c) => c.address);
  const ticked = new Set(
    Object.entries(rowState)
      .filter(([addr, r]) => r.selected && !existing.has(addr))
      .map(([addr]) => addr),
  );
  const setTicked = (next: ReadonlySet<string>) =>
    setRowState((cur) =>
      Object.fromEntries(
        Object.entries(cur).map(([addr, r]) => [addr, { ...r, selected: next.has(addr) }]),
      ),
    );
  const press = useRowPress(tickable, ticked, setTicked);

  /** Ask the server where the candidates it has not answered for yet would be filed.
   *
   * ⚠️ Only the **new** addresses, which is what makes this safe to run beside a 2s candidate
   * poll. The dependency is the candidate count rather than the array, because a re-poll returns a
   * fresh array with the same contents and would otherwise re-run this every tick.
   *
   * A failure is left silent and simply retried on the next arrival: the column falls back to the
   * pending marker, and a red banner over a *preview* would be louder than the thing it describes.
   *
   * 🚨 **One request at a time** (ADR-131 Inc.2). The addresses of the request that is out live in
   * a ref, and `previewBatch` sends nothing while it holds any: before, every candidate that arrived
   * re-sent everything still waiting on its reply, and seven of these overlapped on the PoC box.
   * A success bumps `previewRound`, so what arrived meanwhile goes out as the next single request.
   * A failure does not — it waits for the next arrival, as it always did, rather than retrying a
   * request that keeps failing in a loop.
   */
  const previewInFlight = useRef<ReadonlySet<string>>(new Set());
  const [previewRound, setPreviewRound] = useState(0);
  useEffect(() => {
    if (!canConfig) return;
    // A device already in the tree is not going to be imported, so where it would land is not a
    // question worth a request (ADR-139).
    const batch = previewBatch(
      destinations,
      importableCandidates(candidates, existing),
      previewInFlight.current,
    );
    if (batch.length === 0) return;
    previewInFlight.current = new Set(batch);
    // No stale-reply guard, deliberately: an answer is about an address, not about this render, so
    // a reply that lands after the candidates moved on is still true — and discarding it is what
    // made the page ask for the same addresses again.
    api
      .previewDiscoveryImport(batch)
      .then((p) => {
        previewInFlight.current = new Set();
        setDestinations((cur) => mergePreview(cur, p));
        setAnyPrefixes(p.any_prefixes);
        setPreviewRound((r) => r + 1);
      })
      .catch(() => {
        previewInFlight.current = new Set();
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [candidates.length, existing.size, canConfig, previewRound]);

  const importSelected = () => {
    setImportNote(null);
    setImportError(null);
    setUnmodelled([]);
    const nodes = selectedForImport(candidates, rowState, existing)
      .map((c) => {
        const r = rowState[c.address];
        return {
          address: c.address,
          name: r.name.trim() || c.address,
          profile_id: r.profile_id || undefined,
          credential_id: r.credential_id || undefined,
          vendor: r.vendor.trim() || undefined,
          model: r.model.trim() || undefined,
          sys_descr: backingUp
            ? sysDescrToSend({ profile_id: r.profile_id, sysdescr: c.sysdescr }, profilesById)
            : undefined,
          // ⚠️ `undefined` and `null` are different answers here. Absent means "follow the rule";
          // `null` is the operator choosing the tree root, which the server must not mistake for
          // "unset" and quietly resolve through the range match.
          group_id: r.group_id === undefined ? undefined : r.group_id || null,
        };
      });
    if (nodes.length === 0) {
      setImportError(t('discovery.err.selectOne'));
      return;
    }
    setImporting(true);
    api
      // The folder the sweep was aimed at, so a site's devices arrive filed rather than in a heap
      // at the tree root. Empty when the operator typed a range instead of picking a site, which
      // is the pre-ADR-100 behaviour and still the right answer for an ad-hoc sweep.
      .importDiscovered(
        nodes,
        siteId || undefined,
        filingByPrefix || undefined,
        backingUp
          ? importBackupOf(
              backupLogins,
              cliLogins.map((c) => c.id),
              autoSaving,
            )
          : undefined,
      )
      .then((result) => {
        if (backingUp && backupLogins.length > 0) {
          const { order, only } = toRemember(backupLogins);
          usePrefsStore.getState().setDiscoveryBackupLogins(order, only);
        }
        setUnmodelled(result.config_backup?.no_model ?? []);
        if (result.config_backup?.failed) setImportError(t('discovery.backup.failed'));
        else if (result.config_backup?.auto_save_failed) setImportError(t('nodes:config.autoSave.err'));
        // The sentences come from `importFiling.ts` so the "how many were filed, how many fell
        // back, how many were contested" judgement is somewhere a test can reach it.
        setImportNote(
          importMessage(result, siteLabel || null)
            .map((p) => t(p.key, p.args))
            .join(' '),
        );
        setRowState((cur) => {
          const next = { ...cur };
          for (const n of nodes) if (next[n.address]) next[n.address].selected = false;
          return next;
        });
        // Read the scan once more, so the rows just imported — and any the server skipped as
        // already in the tree — come back marked by the server (ADR-139). A finished sweep is no
        // longer polled, so without this they would stay offered until the page was reloaded.
        // `statusFor` makes a reply harmless if the operator has moved to another sweep meanwhile.
        if (scanId) void poll(scanId, () => true);
      })
      .catch((e: unknown) => setImportError(errMsg(e, t('discovery.err.import'))))
      .finally(() => setImporting(false));
  };

  const selectedRows = selectedForImport(candidates, rowState, existing);
  const selectedCount = selectedRows.length;
  const withModel = selectedRows.filter((c) =>
    hasBackupModel({ profile_id: rowState[c.address].profile_id, sysdescr: c.sysdescr }, profilesById),
  ).length;

  const mayTry = selectedRows.filter((c) =>
    mayTryLogins({ profile_id: rowState[c.address].profile_id, sysdescr: c.sysdescr }, profilesById),
  ).length;

  const withSave = selectedRows.filter((c) =>
    hasSaveModel({ profile_id: rowState[c.address].profile_id, sysdescr: c.sysdescr }, profilesById),
  ).length;
  const autoSaving = canAutoSave && backingUp && autoSaveOn && withSave > 0;

  /** The chosen site's path, for the sentence that says where an import lands. */
  const siteLabel = siteOptions.find((o) => o.id === siteId)?.label ?? '';

  /** Every folder, as depth-ordered paths for the per-row picker. */
  const groupChoices = useMemo(() => groupOptions(groups), [groups]);

  /** Whether the IP-range rule is actually in force.
   *
   * 🚨 **Not `fileByPrefix` on its own.** That starts `true`, but the checkbox is only drawn when
   * some folder carries a range — so on a deployment with none, the state would be on with no
   * control on screen saying so, and the request would carry an option the operator was never
   * offered. An option nobody can see must not be one that is set. */
  const filingByPrefix = fileByPrefix && siteOptions.length > 0;

  /** A folder id as its full path.
   *
   * ⚠️ Reads the whole folder list, not `siteOptions`. A matched folder always carries a range so
   * either would do for the rule's answer — but the operator can override to a folder that carries
   * none, and the cell has to be able to name that one too. */
  const groupPathOf = (id: string) => groupChoices.find((o) => o.id === id)?.path ?? id;

  /** One row's Folder cell (ADR-131).
   *
   * The judgement is in `importFiling.ts`; this only turns it into elements.
   *
   * ⚠️ `siteOptions` resolves the matched folder's path, and it can: it is every folder carrying a
   * range, which is exactly the set the server can match against. A folder the caller may not see
   * is never proposed in the first place, because the match narrows on the same scope.
   *
   * `anyPrefixes` false means the deployment has no ranges at all — a different statement from
   * "this address matched none", and the reason the server reports the two separately. */
  const destinationCell = (address: string, row: RowState) => {
    const label = destinationLabel(destinations.get(address), {
      filing: filingByPrefix,
      fallbackPath: siteLabel || null,
      rootLabel: t('discovery.dest.root'),
      pendingLabel: t('discovery.dest.pending'),
      pathOf: (id) => groupPathOf(id),
    });
    // ⚠️ Not gated on `fileByPrefix`. With the option off a matched row still explains where it
    // could go — that is the half an operator on a real sweep found missing. The `noRanges`
    // override stays gated: "no folder has a range yet" only answers a question the operator has
    // actually asked, which is what ticking the box does.
    const why =
      filingByPrefix && !anyPrefixes
        ? t('discovery.dest.why.noRanges')
        : label.whyKey && t(label.whyKey, label.whyArgs);
    // The picker's value. `undefined` ⇒ the rule decides, and the option showing that says what
    // the rule decided rather than a bare "(automatic)" the operator would have to decode.
    const chosen = row.group_id;
    return (
      <>
        <Select
          value={chosen ?? FOLLOW_RULE}
          onChange={(e) =>
            patchRow(address, {
              group_id: e.target.value === FOLLOW_RULE ? undefined : e.target.value,
            })
          }
          aria-label={t('discovery.cols.destination')}
        >
          <option value={FOLLOW_RULE}>{t('discovery.dest.auto', { folder: label.primary })}</option>
          <option value="">{t('discovery.dest.root')}</option>
          {groupChoices.map((o) => (
            <option key={o.id} value={o.id}>
              {o.path}
            </option>
          ))}
        </Select>
        {/* The explanation belongs to the rule, so it goes when the operator overrides it —
            leaving it would have the cell say "would go to X" under a picker reading Y. */}
        {chosen === undefined && why && <span className="muted disco-dest-why">{why}</span>}
      </>
    );
  };

  return (
    <Page layout="sections">
      <PageHeader
        title={t('nav:nodes.discovery')}
        trail={[{ label: t('nav:sections.nodes') }, { label: t('nav:nodes.discovery') }]}
      />

      <Tabs
        tabs={[
          { key: 'scan', label: t('discovery.tabs.scan') },
          {
            key: 'unregistered',
            label: t('discovery.tabs.unregistered'),
            count: endpointPage?.summary?.unmonitored_total,
          },
        ]}
        active={tab}
        onChange={setTab}
      />

      {tab === 'unregistered' && (
        <SeenOnNetworkCard
          canConfig={canConfig}
          profiles={profiles}
          creds={creds}
          // The Scan tab's own ticked set — remembered from the last sweep, else every SNMP
          // credential (`initialCredentialIds`) — so Detect tries what a range scan would. One
          // list for both tabs: a credential added here is added there, and the reverse.
          snmpCreds={snmpCreds}
          probeCredIds={selectedCredIds}
          onProbeCredsChange={setSelectedCredIds}
          groups={groups}
          page={endpointPage}
          loadMore={loadMoreEndpoints}
          loadingMore={endpointMoreBusy}
          onImported={endpointImported}
        />
      )}

      {tab === 'scan' && (
      <>
      <Card title={t('discovery.scanTitle')}>
        {canConfig ? (
          <>
            {/* ADR-244: what to scan, then Scan, on one row; everything about HOW it scans is one
                folded line below that says what it will use. The toggle exists only when some
                folder carries a range, since with none there is nothing to choose between. */}
            {siteOptions.length > 0 && (
              <div className="disco-toggle">
                <Segmented
                  ariaLabel={t('discovery.target.label')}
                  options={[
                    { value: 'range', label: t('discovery.target.range') },
                    { value: 'site', label: t('discovery.target.site') },
                  ]}
                  value={siteId ? 'site' : 'range'}
                  onChange={(v) => chooseTarget(v === 'site')}
                />
              </div>
            )}

            {/* 🚨 **The site's ranges and the free-text field are one control, in two shapes.**
                Whichever is drawn is what Scan reads (`effectiveSpec`); they are never both on
                screen, because two inputs editing one target leaves nothing on the page saying
                which one the button is about to use. */}
            <div className="disco-target">
              <div className="disco-target-field">
                {siteId ? (
                  <GroupPicker
                    options={siteOptions.map((o) => ({
                      id: o.id,
                      label: o.label,
                      depth: 0,
                      path: o.label,
                    }))}
                    value={siteId}
                    onChange={(id) => {
                      if (id) pickSite(id);
                    }}
                    disabled={inFlight}
                  />
                ) : (
                  <>
                    {/* Multi-line underneath so a pasted list keeps working; `expandTargets`
                        splits on commas and any whitespace, newlines included. */}
                    <TextArea
                      className="mono disco-range"
                      rows={1}
                      aria-label={t('discovery.targetsLabel')}
                      placeholder={t('discovery.targetPlaceholder')}
                      value={targetSpec}
                      onChange={(e) => setTargetSpec(e.target.value)}
                    />
                    {typed.kind === 'count' && (
                      <span className="form-status">
                        {t('discovery.site.addresses', { count: typed.count, max: sweepLimit })}
                      </span>
                    )}
                    {typed.kind === 'invalid' && (
                      <FieldError>{t('discovery.err.badTargets', { max: sweepLimit })}</FieldError>
                    )}
                  </>
                )}
              </div>
            </div>

            {/* Ticks rather than a comma-separated string, because the limit is reached by
                ordinary use: a site's /20 alone comes to 4094 addresses against 4096, so "take
                that one out" is a routine operation and it should not be a text edit. */}
            {siteId && (
              <div className="disco-site-ranges">
                <div role="group" aria-label={t('discovery.site.rangesLabel')}>
                  {/* A range that cannot be swept keeps its row and says why there: IPv6 will never
                      be sweepable, while one that is merely too large could be narrowed in NetBox. */}
                  <CheckList
                    items={siteRows.map((r) => ({
                      key: r.prefix,
                      label: r.prefix,
                      mono: true,
                      sub: r.description || undefined,
                      ...(r.unsweepable
                        ? { blocked: t(`discovery.site.cannot.${r.unsweepable}`, { max: sweepLimit }) }
                        : { detail: t('discovery.site.hosts', { count: r.hosts }) }),
                    }))}
                    selected={checkedPrefixes}
                    onChange={setCheckedPrefixes}
                    disabled={inFlight}
                  />
                </div>
                {/* The total, always, including when it is too big, so an over-large selection
                    does not read as an empty one. */}
                <span className={overLimit ? 'field-error' : 'form-status'}>
                  {shownCount === null
                    ? t('discovery.site.noneTicked')
                    : overLimit
                      ? t('discovery.site.overLimit', { count: shownCount, max: sweepLimit })
                      : t('discovery.site.addresses', { count: shownCount, max: sweepLimit })}
                </span>
              </div>
            )}

            {/* The folded settings (ADR-244 decisions 3 and 4). The values are the last sweep's
                (ADR-134), so after the first sweep this rarely needs opening. A pool with no live
                poller forces it open, because the line saying so is inside. */}
            <Disclosure
              className="disco-how"
              open={howOpen}
              onToggle={setHowOpen}
              summary={
                <>
                  <span className="disco-how-t">{t('discovery.how.title')}</span>
                  <span className="disco-how-sum">
                    {settingsSummary({
                      credentials: selectedCredIds.length,
                      pool,
                      fileByPrefixOffered: siteOptions.length > 0,
                      fileByPrefix,
                      snmpWhenUnreachable,
                    })
                      .map((p) => t(`discovery.how.${p.key}`, p.values))
                      .join(' · ')}
                  </span>
                </>
              }
            >
              <div className="disco-how-body">
                {/* A group, not a <label>: the picker holds controls of its own (a checkbox per row
                    and the order's up / down, ADR-205 Inc.3). */}
                <Fields className="disco-f-creds">
                  <FieldGroup label={t('discovery.credsLabel')}>
                    <CredentialPicker
                      options={snmpCreds}
                      selected={selectedCredIds}
                      onChange={setSelectedCredIds}
                      disabled={inFlight}
                    />
                    <Link className="field-link" to="/nodes/credentials">
                      {t('discovery.manageCreds')} <ArrowRightIcon className="glyph" />
                    </Link>
                  </FieldGroup>
                </Fields>

                <Fields className="disco-how-side">
                  {/* Which site the sweep runs from (ADR-068): before this, a remote-site poller
                      could sweep head office, reach nothing and report an empty success. */}
                  <Field
                    label={t('discovery.pool.label')}
                    error={
                      unroutedPool
                        ? !pool
                          ? t('discovery.pool.anyHint')
                          : t('discovery.pool.deadHint')
                        : null
                    }
                  >
                    <Select
                      value={pool ?? ''}
                      disabled={inFlight}
                      onChange={(e) => setPool(e.target.value || null)}
                    >
                      <option value="">{t('discovery.pool.any')}</option>
                      {pools.map((p) => (
                        <option key={p.name} value={p.name}>
                          {p.name}
                        </option>
                      ))}
                    </Select>
                  </Field>

                  {/* File each device into the folder whose IP range contains it (ADR-131). Drawn
                      only when some folder carries a range, the same expression the toggle above
                      uses. Each result row says where it will go and why. */}
                  {siteOptions.length > 0 && (
                    <CheckField
                      checked={fileByPrefix}
                      onChange={setFileByPrefix}
                      label={t('discovery.fileByPrefix.label')}
                    />
                  )}

                  {/* The ICMP gate (ADR-068 Inc.3). The label carries its cost. The input stays
                      enabled mid-sweep; only the button that acts on it goes away. */}
                  <CheckField
                    checked={snmpWhenUnreachable}
                    disabled={inFlight}
                    onChange={setSnmpWhenUnreachable}
                    label={t('discovery.icmpGate.label')}
                  />
                </Fields>
              </div>
            </Disclosure>

            {/* Last, at the left: the target and the settings are read top to bottom and the
                sweep is started under them (ADR-244 Inc.2 decision 5), as the Config tab starts a
                backup (ADR-240 decision 14). */}
            <Inline gap={8} className="disco-run">
              <Button variant="primary" onClick={startScan} disabled={inFlight}>
                {inFlight ? t('discovery.scanning') : t('discovery.scan')}
              </Button>
              {/* Drawn only while there is something to stop, never disabled (ADR-056). */}
              {canRequestStop(shown?.state) && (
                <Button onClick={requestStop}>{t('discovery.scans.stop')}</Button>
              )}
            </Inline>
          </>
        ) : (
          <PermissionHint permission="manage_config" />
        )}
        {error && <p className="form-error">{error}</p>}
        {/* The 404 case gets its own line, above the progress note. A core that restarted mid-sweep
            answers "no such scan" while a poller may well still be probing, so "nothing here" would
            be the one reading that is definitely wrong. */}
        {unknownScan && <Callout tone="warning">{t('discovery.scans.unknownScan')}</Callout>}
        {failures >= MAX_POLL_FAILURES && !unknownScan && (
          <Callout tone="warning">{t('discovery.scans.pollFailed')}</Callout>
        )}
        {reattached && !unknownScan && note && (
          <p className="muted">{inFlight ? t('discovery.scans.resumed') : t('discovery.scans.resumedDone')}</p>
        )}
        {stopError && <p className="form-error">{stopError}</p>}
        {/* The four honest readings of a stop, in the order they occur. Note what is missing: any
            claim that the sweep *has* stopped while it is still `cancelling`. Core broadcasts the
            request and cannot know who acted, so until the poller reports, "requested" is the whole
            truth — and `finishedAnyway` is the case where the answer turned out to be "it did not
            stop, it completed". */}
        {stopOutcome === 'unsupported' && shown?.state === 'cancelling' && (
          <Callout tone="warning">{t('discovery.scans.stopUnsupported')}</Callout>
        )}
        {stopOutcome === 'requested' && shown?.state === 'cancelling' && (
          <p className="muted">{t('discovery.scans.stopRequested')}</p>
        )}
        {shown?.state === 'cancelled' && (
          <p className="muted">{t('discovery.scans.stoppedNote')}</p>
        )}
        {stopOutcome !== null && shown?.state === 'done' && (
          <p className="muted">{t('discovery.scans.finishedAnyway')}</p>
        )}
        {note && <p className="muted">{note}</p>}
      </Card>

      {scans.length > 0 && (
        <Card title={t('discovery.scans.title')}>
          {/* Deliberately not a table. This screen already carries two, and `MUST_FILTER` treats
              that count as the thing to protect; a third grid would also need a filter row it has
              no use for. The list is capped server-side, so it cannot grow into one. */}
          <ul className="disco-scans">
            {scans.map((s) => {
              const spec = SCAN_STATE_SPECS[scanState(s.state)];
              return (
                <li key={s.scan_id}>
                  <button
                    type="button"
                    className={`disco-scan${s.scan_id === scanId ? ' selected' : ''}`}
                    // Clicking the selected scan again goes back to "no scan selected" — the
                    // state the page starts in, and the one it had no way back to (ADR-073).
                    // ⚠️ This one deselection means more than the others: the page stops following
                    // the scan. The sweep keeps running server-side and clicking the row again
                    // re-attaches to it, which is what `reattached` has always been for.
                    onClick={() => {
                      if (s.scan_id === scanId) {
                        selectScan(null);
                        setReattached(false);
                        return;
                      }
                      selectScan(s.scan_id);
                      setReattached(true);
                    }}
                  >
                    <Badge tone={spec.tone}>{t(spec.labelKey)}</Badge>
                    <span className="muted">
                      {t('discovery.scans.progress', { probed: s.probed, total: s.total })}
                    </span>
                    <span className="muted">
                      {t('discovery.scans.candidates', { count: s.candidate_count })}
                    </span>
                    {/* The route the sweep actually took, not the one that was asked for — the
                        server falls back to "any poller" when a named site has none live. */}
                    <span className="muted">{s.pool ?? t('discovery.pool.any')}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </Card>
      )}

      {candidates.length > 0 && (
        <Card title={t('discovery.resultsTitle')}>
          <ListToolbar
            list={serverToolbarFilters(candCols, { filters, setFilters }, undefined, candCounts)}
            labels={candLabels}
            count={{
              shown: shownCandidates.length,
              total: candidates.length,
              noun: () => t('discovery.filter.candidateNoun'),
            }}
          />
          <div className="disco-table">
            <div className="disco-head">
              <div className="disco-h">
                <SelectAllBox visibleKeys={tickable} selected={ticked} onChange={setTicked} />
              </div>
              {/* Folder, name and profile carry no funnel: they are the operator's *input* for the
                  import about to happen, and filtering a field you are typing into would take the
                  row out from under the cursor. The credential funnel filters on what the scan
                  matched, not on the picker (Inc.12). */}
              <FilterHeaderCell bind={candBind} colKey="address" className="disco-h">
                {t('discovery.cols.address')}
              </FilterHeaderCell>
              <FilterHeaderCell bind={candBind} colKey="identity" className="disco-h">
                {t('discovery.cols.identity')}
              </FilterHeaderCell>
              <div className="disco-h">{t('discovery.cols.destination')}</div>
              <div className="disco-h">{t('discovery.cols.name')}</div>
              <div className="disco-h">{t('discovery.cols.profile')}</div>
              <FilterHeaderCell bind={candBind} colKey="credential" className="disco-h">
                {t('discovery.cols.credential')}
              </FilterHeaderCell>
            </div>
            {shownCandidates.map((c) => {
              const r = rowState[c.address];
              if (!r) return null;
              // A device node already stands at this address (ADR-139). The row stays — it is part
              // of what the sweep found — but it cannot be picked, and it says which node it is.
              const inTree = existing.get(c.address);
              // Looks like a node monitored at another address (ADR-139 Inc.3). Marked and
              // muted like `inTree`, but still pickable: the evidence can be wrong where sites
              // reuse one private address plan, so the operator keeps the last word.
              const alike = inTree ? undefined : sameDevice.get(c.address);
              return (
                <div
                  className={`disco-row ${inTree || alike ? 'existing' : ''} ${rowPressClass(!inTree, r.selected)}`}
                  key={c.address}
                  onClick={(e) => press.onRow(e, c.address)}
                  onMouseDown={press.onRowMouseDown}
                >
                  {/* Wrapper is display:contents on desktop (input stays the grid cell) and a real
                      sticky cell on mobile so the select column stays pinned during h-scroll. */}
                  <div className="disco-check">
                    <input
                      type="checkbox"
                      checked={r.selected && !inTree}
                      disabled={!!inTree}
                      onChange={(e) => press.onBox(e, c.address)}
                    />
                  </div>
                  <span className="mono">
                    {c.address}{' '}
                    {inTree ? (
                      <Badge tone="neutral">{t('discovery.badge.inTree')}</Badge>
                    ) : alike ? (
                      // Its own tone per level, never a status one (ADR-139 Inc.5).
                      <Badge tone={sameDeviceTone(alike)}>
                        {t(sameDeviceBadgeKey(alike))}
                      </Badge>
                    ) : c.reachable ? (
                      <Badge tone="up">{t('discovery.badge.ping')}</Badge>
                    ) : (
                      <span className="muted">{t('discovery.badge.noPing')}</span>
                    )}
                  </span>
                  <span className="disco-identity">
                    {c.sysname && <span className="disco-sysname">{c.sysname}</span>}
                    {c.sysdescr ? (
                      <span className="muted disco-sysdescr" title={c.sysdescr}>
                        {c.sysdescr}
                      </span>
                    ) : (
                      <span className="muted">{t('discovery.noSnmp')}</span>
                    )}
                    {(c.vendor || c.model) && (
                      <span className="disco-makermodel">
                        {[c.vendor, c.model].filter(Boolean).join(' · ')}
                      </span>
                    )}
                    {c.sysobjectid && (
                      <span className="muted mono disco-sysoid" title={t('discovery.sysObjectIdTitle')}>
                        {c.sysobjectid}
                      </span>
                    )}
                  </span>
                  {/* Where this device would land (ADR-131). Read-only: the destination is derived
                      by one rule for the whole request, never chosen per row — which is what keeps
                      ADR-100 decision 10 intact. Drawn with the option off too, because then it
                      answers "where does this land" before the button rather than afterwards. */}
                  <span className="disco-dest">
                    {inTree ? (
                      // Where it already is, rather than where it would go: a folder picker on a row
                      // that cannot be imported would offer a choice that leads nowhere (ADR-139).
                      <>
                        {inTree.nodes.length > 0 && (
                          <span
                            className="disco-dest-to"
                            title={inTree.nodes.map((n) => n.name).join(', ')}
                          >
                            <span className="muted">{t('discovery.existing.as')}</span>{' '}
                            {inTree.nodes.map((n, i) => (
                              <span key={n.id}>
                                {i > 0 && ', '}
                                <Link to={nodeHref(n.id)}>{n.name}</Link>
                              </span>
                            ))}
                          </span>
                        )}
                        {inTree.outside_scope && (
                          <span className="muted disco-dest-why">
                            {t('discovery.existing.outsideScope')}
                          </span>
                        )}
                      </>
                    ) : (
                      <>
                        {alike && (
                          <SameDeviceNote match={alike} hint={t('discovery.sameDevice.hint')} />
                        )}
                        {destinationCell(c.address, r)}
                      </>
                    )}
                  </span>
                  <TextInput
                    value={r.name}
                    disabled={!!inTree}
                    onChange={(e) => patchRow(c.address, { name: e.target.value })}
                  />
                  <Select
                    value={r.profile_id}
                    disabled={!!inTree}
                    onChange={(e) => patchRow(c.address, { profile_id: e.target.value })}
                  >
                    <option value="">{t('discovery.none')}</option>
                    {profiles.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.name}
                      </option>
                    ))}
                  </Select>
                  <Select
                    value={r.credential_id}
                    disabled={!!inTree}
                    onChange={(e) => patchRow(c.address, { credential_id: e.target.value })}
                  >
                    <option value="">{t('discovery.none')}</option>
                    {creds.map((cr) => (
                      <option key={cr.id} value={cr.id}>
                        {cr.name}
                        {cr.id === c.matched_credential_id ? t('discovery.matchedSuffix') : ''}
                      </option>
                    ))}
                  </Select>
                </div>
              );
            })}
          </div>
          {canBackup && selectedCount > 0 && (
            <Fields className="disco-backup">
              <CheckField
                checked={backupOn}
                disabled={importing}
                onChange={setBackupOn}
                label={t('discovery.backup.label', { on: withModel, total: selectedCount })}
              />
              {backupOn && (
                <>
                  <FieldGroup label={t('nodes:config.logins')}>
                    <LoginPicker
                      options={cliLogins}
                      picks={backupLogins}
                      onChange={setBackupPicked}
                      disabled={importing}
                      emptyText={loginsEmptyText(
                        {
                          loading: credsRead === 'loading',
                          error: credsRead === 'failed' ? t('nodes:config.err.logins') : null,
                        },
                        (key) => t(key, { ns: 'nodes' }),
                      )}
                    />
                  </FieldGroup>
                  {canAutoSave && withSave > 0 && (
                    <CheckField
                      checked={autoSaveOn}
                      disabled={importing}
                      onChange={setAutoSaveOn}
                      label={t('nodes:config.autoSave.too', { on: withSave, total: selectedCount })}
                    />
                  )}
                  {autoSaving && (
                    <Callout tone="warning">
                      {t('nodes:config.autoSave.confirm', { count: withSave })}
                    </Callout>
                  )}
                </>
              )}
            </Fields>
          )}
          {canConfig && (
            <Inline gap={12} justify="end">
              {importNote && <span className="disco-import-ok"><CheckIcon className="glyph" /> {importNote}</span>}
              {unmodelled.length > 0 && (
                <Button onClick={() => setPickingModels(true)}>
                  {t('discovery.backup.pickModels', { count: unmodelled.length })}
                </Button>
              )}
              {importError && <span className="disco-import-err">{importError}</span>}
              <Button
                variant="primary"
                onClick={importSelected}
                disabled={
                  selectedCount === 0 ||
                  importing ||
                  !backupReady(backingUp, mayTry, backupLogins)
                }
              >
                {/* Say it is working, not only that it cannot be pressed (ADR-131 Inc.2 decision 14):
                    on the PoC box an import sat for fifteen minutes behind a merely greyed button,
                    and it was pressed again from another machine. */}
                {importing
                  ? t('discovery.importInProgress')
                  : selectedCount > 0
                    ? t('discovery.importSelectedCount', { count: selectedCount })
                    : t('discovery.importSelectedNone')}
              </Button>
            </Inline>
          )}
        </Card>
      )}
      </>
      )}
      {pickingModels && (
        <ConfigBackupSwitchOnModal
          target={{ kind: 'nodes', ids: unmodelled }}
          onClose={() => setPickingModels(false)}
          onSaved={() => {
            setPickingModels(false);
            setUnmodelled([]);
          }}
        />
      )}
    </Page>
  );
}

/** Discovery ▸ Unregistered devices (ADR-043 Increment 3, widened by ADR-179).
 *
 *  The passive half of discovery: addresses the fleet has seen that Yagra does not monitor — in a
 *  router's ARP cache, as an LLDP/CDP neighbour's management address, as an OSPF/BGP peer, or as the
 *  sender of syslog/traps no node claimed. It needs no operator action and no scan. ARP is the one
 *  source that ships switched off, so the coverage line still says which kind of ARP answer this is
 *  (`coverageOf` in `discoveredEndpoints.ts`); the other sources are collected by default.
 *
 *  The list itself is read by the page, which needs its count for the tab label.
 *
 *  Importing goes through the same node writer the scan import uses, so classification happens on the
 *  new node's first identity probe exactly as it does for a scanned device. */
function SeenOnNetworkCard({
  canConfig,
  profiles,
  creds,
  snmpCreds,
  probeCredIds,
  onProbeCredsChange,
  groups,
  page,
  loadMore,
  loadingMore,
  onImported,
}: {
  canConfig: boolean;
  profiles: ProfileSummary[];
  creds: CredentialSummary[];
  snmpCreds: CredentialSummary[];
  probeCredIds: string[];
  onProbeCredsChange: (ids: string[]) => void;
  /** The folders the caller can see — where "Monitor" may put a device (ADR-179 Inc.8). */
  groups: NodeGroup[];
  page: DiscoveredEndpointPage | null;
  loadMore: () => void;
  loadingMore: boolean;
  onImported: (id: string) => void;
}) {
  const { t } = useTranslation('monitoring');
  // The node an endpoint was seen by, and the one it already is, as names. `EntityName` renders a
  // name it is handed and resolves nothing, so passing it the id showed a raw UUID.
  const { nodeName } = useEntityNames();
  // Where Monitor puts a device: one choice for the whole list, as a range scan has one for its
  // sweep (ADR-179 Inc.8 decision 3). Not remembered — the scan's site picker is not either.
  const [destination, setDestination] = useState<SetupDestination>(DEFAULT_SETUP_DESTINATION);
  // Detect, the two dropdowns and Monitor for every row — the same state the Neighbors tab uses
  // (ADR-179 Inc.3), so the two surfaces cannot drift apart.
  const setup = useEndpointSetup({ profiles, creds, probeCredIds, destination, groups });
  const [note, setNote] = useState<string | null>(null);
  const epCols = useMemo(() => endpointColumns(t), [t]);
  const epLabels = useMemo(() => endpointLabels(t), [t]);
  // In the URL under `endpoints.` (ADR-153). This table's default *narrows* to unmonitored
  // endpoints — see `ENDPOINT_DEFAULT_MONITORED` — and that default is the column's own
  // `defaultSelection`, so a bare URL opens the narrowed view and choosing "all" writes
  // `endpoints.monitored=`. The row count always shows the total beside it, because the default
  // hides rows.
  const { filters: epFilters, setFilters: setEpFilters } = useFilterParams(epCols, ENDPOINT_FILTER_PREFIX);
  // The observer's port as it named it, or its ifIndex when no neighbour table named one.
  const viaPort = (e: DiscoveredEndpoint): string | null =>
    portName(e) ?? (e.via_ifindex != null ? t('discovery.seen.port', { n: e.via_ifindex }) : null);

  const promote = async (e: DiscoveredEndpoint) => {
    setNote(null);
    if (await setup.monitor(e)) {
      setNote(t('discovery.seen.imported', { addr: e.ip }));
      onImported(e.id);
    }
  };

  const coverage = coverageOf(page?.summary as DiscoveredEndpointPage['summary']);
  const all = page?.endpoints ?? [];
  // The "unmonitored only" default is what this table has always done, unconditionally and with
  // nothing on screen saying so — see `discoveryFilters.ts`. It is a control now, so an endpoint
  // that disappeared because someone else imported it can be told from one no longer being seen.
  const endpoints = all.filter(buildPredicate(epCols, epFilters, Date.now()));
  const epCounts = Object.fromEntries(
    epCols
      .filter((c) => c.filter.kind === 'enum')
      .map((c) => [c.key, facetCounts(all, epCols, epFilters, c.key, Date.now())]),
  );
  const epBind = {
    columns: epCols,
    filters: epFilters,
    onChange: setEpFilters,
    counts: epCounts,
    labels: epLabels,
  };

  // `off` names the switch as a link to the screen that holds it (ADR-200 Inc.11); the
  // other two have no `<lnk/>` and ignore the component.
  const coverageLine = (
    <Trans
      t={t}
      i18nKey={`discovery.seen.coverage.${coverage}`}
      values={{
        observed: page?.summary?.observed_total ?? 0,
        nodes: page?.summary?.nodes_reporting ?? 0,
        truncated: page?.summary?.truncated_nodes ?? 0,
      }}
      components={{ lnk: <ScreenLink to="/settings/system" /> }}
    />
  );

  return (
    <Card title={t('discovery.seen.title')}>
      {/* What Detect tries, in order — the Scan tab's picker, over the same list. Drawn only with
          the permission Detect needs (ADR-056): without it there is nothing to try them with. */}
      {canConfig && (
        <Fields className="disco-seen-fields">
          {/* A group: the picker is a list of checkboxes with their own labels. */}
          <FieldGroup
            label={t('discovery.credsLabel')}
            infoKey="monitoring:discovery.seen.detect.credsOrder.info"
          >
            <CredentialPicker options={snmpCreds} selected={probeCredIds} onChange={onProbeCredsChange} />
            <Link className="field-link" to="/nodes/credentials">
              {t('discovery.manageCreds')} <ArrowRightIcon className="glyph" />
            </Link>
          </FieldGroup>
          <EndpointDestination
            groups={groups}
            value={destination}
            onChange={setDestination}
            offerFilingByRange={setup.offerFilingByRange}
          />
        </Fields>
      )}
      {coverage === 'sampled' ? (
        <Callout tone="warning">{coverageLine}</Callout>
      ) : (
        <p className="muted">{coverageLine}</p>
      )}
      {/* One sentence for the empty list, which used to be a paragraph above it at all times. */}
      {page && all.length === 0 && <p className="muted">{t('discovery.seen.empty')}</p>}
      {all.length > 0 && (
        // "Clear all" goes back to *this table's* default, not to the empty state: "unmonitored
        // only" is the view an operator expects to land on here. `defaultFilters` is that view,
        // because the narrowing is the column's `defaultSelection`.
        <ListToolbar
          list={serverToolbarFilters(
            epCols,
            { filters: epFilters, setFilters: setEpFilters },
            undefined,
            epCounts,
          )}
          labels={epLabels}
          count={{
            shown: endpoints.length,
            total: all.length,
            noun: () => t('discovery.seen.filter.endpointNoun'),
            // Always paired with the total, because the default already narrows.
            showTotal: 'always',
          }}
        />
      )}
      {/* While more pages remain, say how much of the list is on screen and that the filters only
          search that much (ADR-179 Inc.6 decision 2). */}
      {page?.next && (
        <p className="muted">
          {t('discovery.seen.more.loaded', {
            loaded: all.length,
            total: page.summary.unmonitored_total,
          })}
        </p>
      )}
      {/* ⚠️ Gated on `all`, the UNFILTERED list, not on `endpoints`. Gating on the filtered one made
          the header and the filter row vanish the moment a filter matched nothing — taking the
          controls that would undo it along with the rows. `AlertRows`' toolbar slot carries the
          same warning, and this shipped with the mistake anyway. */}
      {all.length > 0 && (
        <div className="disco-seen-table">
          <div className="disco-seen-head">
            <FilterHeaderCell bind={epBind} colKey="ip" className="disco-h">
              {t('discovery.seen.cols.address')}
            </FilterHeaderCell>
            <FilterHeaderCell bind={epBind} colKey="mac" className="disco-h">
              {t('discovery.seen.cols.mac')}
            </FilterHeaderCell>
            <FilterHeaderCell bind={epBind} colKey="via" className="disco-h">
              {t('discovery.seen.cols.seenBy')}
            </FilterHeaderCell>
            {/* One header over the last three tracks: the profile and credential inputs only
                appear once a Detect has answered (ADR-179 Inc.2 decision 7), so naming them over an
                empty column would label nothing. */}
            {/* Its funnel is the "monitored" one: that filter's track is the last of the three. */}
            <FilterHeaderCell bind={epBind} colKey="monitored" className="disco-h disco-seen-setup">
              {t('discovery.seen.cols.setup')}
            </FilterHeaderCell>
          </div>
          {endpoints.map((e) => {
            return (
              <div className="disco-seen-row" key={e.id}>
                <span className="disco-seen-addr">
                  <span className="mono">{e.ip}</span>
                  {/* Device-supplied (an LLDP system name, a syslog hostname): rendered as text. */}
                  {e.name && (
                    <span className="muted disco-seen-name" title={e.name}>
                      {e.name}
                    </span>
                  )}
                </span>
                <span className="mono muted">{e.mac ?? t('discovery.seen.noMac')}</span>
                <span className="disco-seen-via">
                  <span className="disco-seen-sources">
                    {sourcesOf(e).map((s) => (
                      <Badge key={s} tone="neutral">
                        {t(`discovery.seen.source.${s}`)}
                      </Badge>
                    ))}
                  </span>
                  {e.via_node ? (
                    <span>
                      <EntityName name={nodeName(e.via_node)} id={e.via_node} />
                      {viaPort(e) != null && <span className="muted mono"> · {viaPort(e)}</span>}
                    </span>
                  ) : e.evidence.every((ev) => ev.via_node == null) ? null : (
                    // Seen by a node that has since been deleted. A row only a syslog or trap
                    // sender vouches for never had one, and says nothing here.
                    <span className="muted">{t('discovery.seen.viaGone')}</span>
                  )}
                </span>
                {isUnmonitored(e) ? (
                  // One cell over the last three tracks, whose face follows `detectPhase`: Detect
                  // alone until it has answered, then the two dropdowns — filled when it found
                  // something, empty to pick by hand when it did not. Not drawn without the
                  // permission (ADR-056): every control in it is a write.
                  <div className="disco-seen-setup">
                    {canConfig && isSenderOnly(e) ? (
                      // A forgeable address: listed as information, never probed or imported
                      // (ADR-179 Inc.5).
                      <span className="muted">{t('discovery.seen.senderOnly')}</span>
                    ) : canConfig && (
                      <EndpointSetupCell
                        target={e}
                        setup={setup}
                        profiles={profiles}
                        creds={creds}
                        probeCredCount={probeCredIds.length}
                        onMonitor={() => void promote(e)}
                      />
                    )}
                  </div>
                ) : (
                  // Already a device node (ADR-139). The form and the button are not drawn: pressing
                  // Monitor here could only be refused, and the list offers this row only when the
                  // operator asked to see monitored endpoints too. Three cells, because the grid
                  // has three tracks here — the node takes the profile's, the badge the button's.
                  <>
                    <span className="disco-dest-to">
                      <span className="muted">{t('discovery.existing.as')}</span>{' '}
                      {/* Non-null here: `isUnmonitored` is exactly `promoted_node_id == null`. */}
                      <EntityName
                        name={nodeName(e.promoted_node_id ?? '')}
                        id={e.promoted_node_id ?? undefined}
                      />
                    </span>
                    <span />
                    <Badge tone="neutral">{t('discovery.badge.inTree')}</Badge>
                  </>
                )}
              </div>
            );
          })}
          {endpoints.length === 0 && (
            <p className="muted disco-seen-empty">{t('common:filter.noMatch')}</p>
          )}
        </div>
      )}
      {!canConfig && (
        <PermissionHint permission="manage_config" />
      )}
      {setup.error && <p className="form-error">{setup.error}</p>}
      {note && <p className="disco-import-ok"><CheckIcon className="glyph" /> {note}</p>}
      {page?.next && (
        <Inline justify="center">
          <Button onClick={loadMore} disabled={loadingMore}>
            {t('discovery.seen.more.button', { n: ENDPOINT_PAGE_SIZE })}
          </Button>
        </Inline>
      )}
    </Card>
  );
}
