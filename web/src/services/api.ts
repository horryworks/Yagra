// SPDX-License-Identifier: AGPL-3.0-only
// The single typed boundary to the Yagra-core northbound API (coding-conventions: never
// scatter raw fetch across components). All calls go through `api`; errors surface as a
// typed `ApiError` decoded from the fixed error envelope (ADR-019).
//
// Every method addresses the API by its **contract path** — the template key from the generated
// `api/schema.d.ts` — so the URL, the method, the path/query parameters and the request body are
// all checked against what the Rust handlers actually serve (ADR-035). A renamed endpoint or a
// dropped parameter is now a compile error here instead of a 404 in front of an operator.

import type {
  Alert,
  Join,
  TagMatch,
  ApiPortAccepted,
  ApiPortSettings,
  BusRemoteAccepted,
  BusRestartAccepted,
  BusStatus,
  AlertHistoryQuery,
  AlertHistoryRow,
  RankedAlertNodes,
  AlertTransition,
  AnalysisFinding,
  AnalysisJob,
  AnalysisJobInput,
  AnalysisSchedule,
  AnalysisScheduleInput,
  ApiErrorBody,
  CalendarBucket,
  AuditQuery,
  AuditRow,
  AuthMe,
  ChannelConfigInput,
  ClassificationRule,
  ClassificationRuleInput,
  ReclassifyApplied,
  ReclassifyLocked,
  DuplicateNodesView,
  OverlapRuleBody,
  SubnetOverlapsView,
  ReclassifyView,
  CollectionKind,
  CollectionTemplate,
  ConfigBundle,
  SupportFile,
  SupportFileRequest,
  SupportConversation,
  SupportRequests,
  SupportSendRequest,
  CredentialSummary,
  RevealedCredential,
  ConfigBackupListState,
  ConfigBackupPlan,
  ConfigBackupRow,
  ConfigBackupFetchResult,
  ConfigBackupSwitchResult,
  ConfigAutoSaveSwitchResult,
  ConfigBackupScheduleBody,
  ConfigBackupScheduleView,
  ConfigSearchResult,
  ConfigRuleCounts,
  ConfigRuleInput,
  ConfigRuleView,
  ConfigRuleViolations,
  NodeConfigRule,
  GitAuth,
  PushStatusView,
  RemoteTestResult,
  RemoteView,
  ConfigBackupView,
  AttemptView,
  ConfigAttemptLog,
  ConfigVersion,
  ConfigText,
  ConfigDiff,
  BackupInput,
  LoginProtocol,
  ScanMode,
  DiscoveryCandidate,
  DiscoveryScan,
  DiscoveryScanSummary,
  CancelRequested,
  EventRow,
  EventRule,
  EventRuleInput,
  EventRuleTestResult,
  EventSource,
  EventStatBucket,
  EventTimeBucket,
  FleetCoverage,
  FleetGroupSummary,
  FleetSummary,
  FleetWatch,
  FlowAsAgg,
  FlowConversation,
  FlowDetail,
  FlowExporterAgg,
  FlowFilters,
  FlowPoint,
  FlowPortAgg,
  FlowProtoAgg,
  FlowTalker,
  GroupNodesResult,
  GroupType,
  ImportReport,
  InterfaceHeatmap,
  InterfaceRow,
  NodeVlan,
  RankedInterfaces,
  InterfaceTopMetric,
  InterfaceSeries,
  MaintenanceScopeLevel,
  MaintenanceWindow,
  MatchingThreshold,
  CloudDevice,
  CloudOrg,
  CloudOrgOption,
  CloudProvider,
  CloudProviderInfo,
  MerakiCreated,
  OrgRemovalPreview,
  MerakiDevice,
  MerakiFullSync,
  MerakiImported,
  MerakiNetwork,
  MerakiOrg,
  MerakiOrgOption,
  MetricAgg,
  MetricKind,
  MetricRange,
  MetricReading,
  NetboxServer,
  CensusServer,
  CensusTestResult,
  CensusSyncView,
  CensusDepthRemoval,
  CensusFolderDepth,
  NetboxSiteIdFields,
  NetboxSyncView,
  NetboxTestResult,
  NodeMetricEntry,
  MetricTopAgg,
  MibCatalogEntry,
  NodeDetail,
  NodeGroup,
  PrefixGapReport,
  PrefixGapSitesView,
  Pins,
  MovePreview,
  SubtreeMovePreview,
  ImportPreview,
  NodeNameEntry,
  NodePage,
  NodeSearchResult,
  NodeStatus,
  MonitoringGap,
  NodeAssignment,
  NodeAvailability,
  InvestigateReport,
  FolderInvestigateReport,
  NotificationChannel,
  PollerHealth,
  PollerNodesResponse,
  PollersResponse,
  PoolsResponse,
  PoolTakeoverResult,
  SystemHealth,
  SystemHostsResponse,
  HostMetricRange,
  VersionInfo,
  UpgradeStatus,
  AlignPollersAccepted,
  UpgradeRunAccepted,
  RelocationStatus,
  RelocationLog,
  RelocationAccepted,
  RelocationRequest,
  ProfileSummary,
  ProfileInput,
  ReportDefinition,
  ReportDefinitionInput,
  ReportRun,
  ReportRunDetail,
  ReportSchedule,
  ReportScheduleInput,
  ReportSectionDef,
  Role,
  RoleMatrix,
  NotificationDefaultRoute,
  RoutingRule,
  RoutingRuleBody,
  RoutingCatchAll,
  RoutingCoverage,
  RulePreview,
  Severity,
  GroupingExceptionBody,
  NodeTags,
  TagRewritten,
  RegisteredTags,
  TagSuggestions,
  DeliveryHoursConfig,
  HeldNotification,
  ChannelKind,
  NotifyEvent,
  TemplatePreview,
  PreviewSample,
  BuiltinSubjectTemplate,
  ChannelTestResult,
  DeliveryQuery,
  DeliveryRow,
  TemplateVariable,
  SavedFinding,
  SavedFindingsQuery,
  Scope,
  StateHistory,
  SuppressionExemption,
  ThroughputRange,
  StoredCollectionItem,
  ThresholdInput,
  ThresholdPage,
  ThresholdQuery,
  RankedNodes,
  LinkOverrideRow,
  LinkOverrideAction,
  AlertGroupingConfig,
  GroupingLevel,
  MapLevel,
  UrlCheckConfig,
  DnsCheckConfig,
  CurrentNeighbors,
  DnsChainCurrent,
  DnsChainHistoryPage,
  NeighborConfig,
  NeighborHistoryPage,
  HostLocation,
  DiscoveredEndpointPage,
  WirelessApPage,
  WirelessControllerSummary,
  WlanApState,
  ImportResult,
  DnsRecordType,
  UserKind,
  UserSummary,
  LdapConfigInput,
  LdapConfigView,
  WebTlsStatus,
  LdapTestResult,
  OidcProviderSummary,
  OidcProviderInput,
  ApiTokenSummary,
  ApiTokenInput,
  CreatedApiToken,
  ForwardDestination,
  ForwardDestinationInput,
  ForwardStatus,
  ForwardTestResult,
  LlmConfigInput,
  LlmConfigResponse,
  LlmTestResult,
  RcaReport,
  RcaRequestInput,
  RetentionPolicy,
  RetentionValues,
  CredentialHealth,
  RediscoverApplied,
  NameFromDeviceBody,
  NameFromDevicePreview,
  NameFromDeviceResult,
  RediscoverApplyBody,
  RediscoverView,
  StartedRediscovery,
  NodeAddressChanged,
  ReceptionAccepted,
  ReceptionSettings,
  WebuiUrl,
} from '../types/api';
import type { DiscoverySettingsBody } from '../pages/neighborSettings';
import type { PreviewQuery } from '../pages/rulePreview';
import { filenameFromDisposition } from '../lib/download';
import { holdReloadWhile } from '../lib/reloadHold';
import { buildUrl, type Op, type Ok, type OptsArg, type PathsWith } from './typedPaths';

/** Request body to create a collection item (scalar or table). */
export interface CollectionItemInput {
  metric_name: string;
  oid: string;
  collection: CollectionKind;
  metric_kind: MetricKind;
  enabled?: boolean;
}

// Origin prefix, empty by default. The contract paths already carry `/api/v1`, so this exists only
// to point a dev build at a core on another host (`VITE_API_BASE=https://core.example.net`) — it is
// an origin, never a path fragment.
const BASE = (import.meta.env.VITE_API_BASE as string | undefined) ?? '';
const TOKEN_KEY = 'yagra_token';

let authToken: string | null =
  typeof localStorage !== 'undefined' ? localStorage.getItem(TOKEN_KEY) : null;

/** Set (or clear) the bearer token, persisting it across reloads. */
export function setToken(token: string | null): void {
  authToken = token;
  if (typeof localStorage === 'undefined') return;
  if (token) localStorage.setItem(TOKEN_KEY, token);
  else localStorage.removeItem(TOKEN_KEY);
}

/** The current bearer token, if logged in. */
export function getToken(): string | null {
  return authToken;
}

// ── Anonymous preview (ADR-123 decision 8) ────────────────────────────────────────────────────────
//
// While this is on, every request goes out **without** the bearer token, so a signed-in admin sees
// exactly what an anonymous visitor sees. It is the only way to find a widget whose `reads`
// declaration is wrong: the admin's own session answers every call, so a missing declaration is
// invisible until a stranger hits it.
//
// 🚨 It is process-wide, and that is a real hazard — a background poll from another mounted screen
// would also lose its credential. Two things contain it: the preview is only reachable from the
// public-board editor, and that editor forces edit mode off and unmounts everything else while it
// is on. `PublicDashboardPage` clears it on unmount, unconditionally.
//
// ⚠️ Never leave a write path reachable while it is on. A `PUT` sent without a token is refused by
// the server, so nothing can be corrupted — but the operator would see a save fail for a reason
// the screen never explained.
let anonymousPreview = false;

/** Turn the anonymous preview on or off. See the note above before adding a second caller. */
export function setAnonymousPreview(on: boolean): void {
  anonymousPreview = on;
}

/** Whether requests are currently being sent without a credential. */
export function isAnonymousPreview(): boolean {
  return anonymousPreview;
}

/** The token a request should actually carry — `null` while previewing as an anonymous visitor. */
function requestToken(): string | null {
  return anonymousPreview ? null : authToken;
}

// Invoked when a request fails auth with a token already attached — i.e. the stored token
// has gone stale (most commonly: yagra-core restarted and dropped its in-memory sessions).
// The app registers a handler to flip auth state off and prompt a fresh sign-in, instead of
// surfacing a raw 401 from a write the user thought they were authorized for.
let onUnauthorized: (() => void) | null = null;
export function setUnauthorizedHandler(handler: (() => void) | null): void {
  onUnauthorized = handler;
}

// Drop a stale session and trigger the app's re-sign-in prompt. `request` handles its own 401s
// inline; the SSE client (services/sse.ts) handles its 401s out of band and calls this so both
// paths share one source of truth for "the stored token is no longer valid".
export function notifyAuthFailure(): void {
  if (!authToken) return;
  setToken(null);
  onUnauthorized?.();
}

/** A decoded API error carrying the stable machine-readable `code`. */
export class ApiError extends Error {
  constructor(
    public readonly code: string,
    message: string,
    public readonly status: number,
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

/** The server's message for a failed call, or a localized fallback for anything else (network
 *  drop, aborted fetch, a thrown non-Error). Every `.catch` that surfaces text to the operator
 *  goes through this, so an unexpected throw can never leak a raw stack string into the UI.
 *  It lives beside {@link ApiError} because that is the only type it inspects — it used to be
 *  copy-pasted, byte-identical, into 29 components and pages. */
export function errMsg(e: unknown, fallback: string): string {
  return e instanceof ApiError ? e.message : fallback;
}

function request<T>(path: string, init?: RequestInit): Promise<T> {
  // A write that is still being sent holds back an automatic reload (ADR-290): moving to another
  // screen lets it finish, a reload would cut it off.
  const writes = init?.method !== undefined && init.method !== 'GET';
  return writes ? holdReloadWhile(send<T>(path, init)) : send<T>(path, init);
}

async function send<T>(path: string, init?: RequestInit): Promise<T> {
  // Attach the bearer token when logged in; otherwise keep the single-arg call shape
  // for plain GETs (tests assert on it).
  let finalInit = init;
  const token = requestToken();
  if (token) {
    const headers = new Headers(init?.headers);
    headers.set('Authorization', `Bearer ${token}`);
    finalInit = { ...init, headers };
  }
  const res = finalInit ? await fetch(`${BASE}${path}`, finalInit) : await fetch(`${BASE}${path}`);
  if (!res.ok) {
    let code = 'http_error';
    let message = `request failed with status ${res.status}`;
    try {
      const body = (await res.json()) as ApiErrorBody;
      if (body?.error) {
        code = body.error.code;
        message = body.error.message;
      }
    } catch {
      // Non-JSON error body — keep the generic message.
    }
    // A 401 while a token was attached means the stored token is no longer valid; drop it
    // and let the app re-prompt for sign-in. (Bad-credentials at /auth/login never hits this:
    // no token is attached yet during login.)
    // ⚠️ `requestToken()`, not `authToken`: during an anonymous preview a 401 is the *expected*
    // answer, and dropping the admin's session because they looked at their own public board would
    // sign them out of the app.
    if (res.status === 401 && token) {
      setToken(null);
      onUnauthorized?.();
    }
    throw new ApiError(code, message, res.status);
  }
  // 204 No Content: only ever returned by endpoints typed `Promise<void>` (DELETEs, PUT
  // toggles), so the `undefined as T` is sound. A body-returning endpoint must not 204.
  if (res.status === 204) return undefined as T;
  // …but 204 is not the only body-less success. A 202 may or may not carry one — `POST
  // /system/upgrade/apply` answers with the accepted run, `POST /system/upgrade/check` answers
  // with nothing at all — so the status cannot decide it and neither can `T`, which is erased.
  // Ask the response instead. Getting this wrong is not a type error and not a server error: the
  // request succeeds, the work happens, and `res.json()` throws `Unexpected end of JSON input`
  // over an empty body, so the caller reports a failure that did not occur. That is exactly how
  // the check button first behaved — the updater re-read the registry every time it was pressed
  // while the page said it could not ask.
  // `headers` is optional-chained because the fetch fakes in `api.test.ts` supply only `status`
  // and `json`; a fake without headers keeps the parsing path it has always taken.
  if (res.headers?.get('content-length') === '0') return undefined as T;
  return (await res.json()) as T;
}

/** Pick the arm of a query-dependent response union.
 *
 *  Three endpoints answer with a different shape depending on a query parameter — `?resolved=` on
 *  the node collection set, `?group_by=` on the event summary. OpenAPI keys a response schema off
 *  the status code only, so the contract can say no more than "one of these"; which one is settled
 *  by the argument the wrapper just passed. Stating that here keeps it beside the query that
 *  determines it, instead of pushing a union onto every caller that cannot narrow it either. */
function arm<T>(p: Promise<unknown>): Promise<T> {
  return p as Promise<T>;
}

/** A file download: the bytes plus the name the server gave them.
 *
 *  Two endpoints stream an attachment rather than JSON, so they cannot go through `apiGet` — and
 *  neither can be a plain anchor `href`, because an anchor carries no `Authorization` header and
 *  would 401 on any auth-enabled deployment. This is the one implementation of that; the report
 *  export grew its own first and the support bundle would have been the second copy of the same
 *  22 lines, differing in a URL (extensibility §3). */
function fetchBlob(url: string, fallbackCode: string, init?: RequestInit): Promise<Download> {
  return holdReloadWhile(sendForBlob(url, fallbackCode, init));
}

async function sendForBlob(
  url: string,
  fallbackCode: string,
  init?: RequestInit,
): Promise<Download> {
  // `init` exists for one caller and the reason is worth stating: issuing a poller token is a POST
  // whose *response* is the archive, because the token exists only at that instant (ADR-065 Inc.4).
  // It is not a download of a resource that could be fetched again.
  const headers: Record<string, string> = { ...(init?.headers as Record<string, string>) };
  // `requestToken()`, as `request` does — never `authToken` directly, which would send the
  // admin's bearer during an anonymous preview.
  const token = requestToken();
  if (token) headers.Authorization = `Bearer ${token}`;
  const res = await fetch(`${BASE}${url}`, { ...init, headers });
  if (!res.ok) {
    let code = fallbackCode;
    let message = `download failed with status ${res.status}`;
    try {
      const body = (await res.json()) as ApiErrorBody;
      if (body?.error) {
        code = body.error.code;
        message = body.error.message;
      }
    } catch {
      // Non-JSON error body — keep the generic message.
    }
    // 🚨 The same rule as `request`, and this was the one sender without it. After a core restart
    // dropped its sessions, every download — a poller's token kit, the support bundle, a report
    // export, the relocation archive — answered 401 into a dialog, left the dead token in place
    // and `authed` true, and so failed identically on every retry with nothing prompting a sign-in.
    if (res.status === 401 && token) {
      setToken(null);
      onUnauthorized?.();
    }
    throw new ApiError(code, message, res.status);
  }
  return {
    blob: await res.blob(),
    filename: filenameFromDisposition(res.headers.get('content-disposition')),
  };
}


/** Send a file as a raw request body, reporting progress as it goes.
 *
 *  XHR rather than `fetch` for one reason: no browser reports *upload* progress through `fetch`,
 *  and this is the only call in the app where the body is large enough for that to matter — a
 *  multi-gigabyte image archive over a slow link, with nothing on screen, is indistinguishable
 *  from a hung page. Error decoding matches {@link request} so the same ADR-019 envelope surfaces
 *  as the same {@link ApiError}. */
function uploadRaw<T>(
  url: string,
  file: Blob,
  onProgress?: (fraction: number) => void,
): Promise<T> {
  const sent = new Promise<T>((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', `${BASE}${url}`);
    if (authToken) xhr.setRequestHeader('Authorization', `Bearer ${authToken}`);
    xhr.setRequestHeader('content-type', 'application/octet-stream');
    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable && e.total > 0) onProgress?.(e.loaded / e.total);
    };
    xhr.onerror = () => reject(new ApiError('network_error', 'the upload could not be sent', 0));
    xhr.onabort = () => reject(new ApiError('aborted', 'the upload was cancelled', 0));
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve((xhr.responseText ? JSON.parse(xhr.responseText) : undefined) as T);
        return;
      }
      let code = 'http_error';
      let message = `request failed with status ${xhr.status}`;
      try {
        const body = JSON.parse(xhr.responseText) as ApiErrorBody;
        if (body?.error) {
          code = body.error.code;
          message = body.error.message;
        }
      } catch {
        // Non-JSON error body — keep the generic message.
      }
      if (xhr.status === 401 && authToken) notifyAuthFailure();
      reject(new ApiError(code, message, xhr.status));
    };
    xhr.send(file);
  });
  return holdReloadWhile(sent);
}

/** A downloaded attachment. `filename` is `null` when the server sent no usable one. */
export interface Download {
  blob: Blob;
  filename: string | null;
}

/** JSON request body init for a mutating call. */
function jsonBody(method: string, body: unknown): RequestInit {
  return {
    method,
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  };
}

// The four contract-checked entry points. `path` is the template key from `api/schema.d.ts`, and
// everything else — which parameters exist, which are required, the body shape, the success type —
// is derived from it. The `as never` is the one place the generic plumbing needs help: TypeScript
// cannot see through the unresolved conditional types to `buildUrl`'s plain record.

function apiGet<P extends PathsWith<'get'>>(
  path: P,
  ...args: OptsArg<Op<P, 'get'>>
): Promise<Ok<Op<P, 'get'>>> {
  return request(buildUrl(path, args[0] as never));
}

function apiPost<P extends PathsWith<'post'>>(
  path: P,
  ...args: OptsArg<Op<P, 'post'>>
): Promise<Ok<Op<P, 'post'>>> {
  const opts = args[0] as { body?: unknown } | undefined;
  return request(buildUrl(path, args[0] as never), jsonBody('POST', opts?.body ?? {}));
}

function apiPut<P extends PathsWith<'put'>>(
  path: P,
  ...args: OptsArg<Op<P, 'put'>>
): Promise<Ok<Op<P, 'put'>>> {
  const opts = args[0] as { body?: unknown } | undefined;
  return request(buildUrl(path, args[0] as never), jsonBody('PUT', opts?.body));
}

// No DELETE in the contract declares a request body, so this never sends one.
function apiDelete<P extends PathsWith<'delete'>>(
  path: P,
  ...args: OptsArg<Op<P, 'delete'>>
): Promise<Ok<Op<P, 'delete'>>> {
  return request(buildUrl(path, args[0] as never), { method: 'DELETE' });
}

/** The from/to(/limit) + optional-filter query shared by the flow endpoints (ADR-031).
 *  Filters (proto/port/peer) and `dir` are sent only when set; core parses/validates them. */
function flowQuery(
  opts: {
    from: number;
    to: number;
    limit?: number;
    dir?: 'src' | 'dst';
  } & FlowFilters,
) {
  return {
    from: opts.from,
    to: opts.to,
    limit: opts.limit ?? undefined,
    proto: opts.proto != null ? String(opts.proto) : undefined,
    port: opts.port != null ? String(opts.port) : undefined,
    peer: opts.peer || undefined,
    asn: opts.asn != null ? String(opts.asn) : undefined,
    dir: opts.dir || undefined,
  };
}

/** Every filter dimension the event log and its aggregates share (no paging cursor).
 *
 *  One interface for both because they must stay the same set: a facet count that ignored a filter
 *  the list applies would put numbers beside the list that disagree with it. The Rust side asserts
 *  the same thing from its end (`every_query_surface_offers_the_same_event_filter_dimensions`).
 *  Blank fields are dropped; core parses and validates them. */
export interface EventStatsFilter {
  start?: string;
  end?: string;
  /** One kind, or several comma-joined. Commas rather than repeated parameters because `buildUrl`
   *  uses `params.set` and every token is a closed-set `[a-z_]` word, so there is nothing to
   *  collide (ADR-053). */
  kind?: string;
  /** Rule outcomes, comma-joined. */
  action?: string;
  /** Syslog severities (0–7), comma-joined. */
  severity?: string;
  node_id?: string;
  matched?: boolean;
  q?: string;
  regex?: boolean;
  /** Message-only condition, with the same word rules as `q`. */
  msg?: string;
  msg_regex?: boolean;
  msg_not?: boolean;
  /** Source condition: the event's IP or the attributed node's name. No regex form — see the API
   *  docs for why the node-name half makes one mean two different things per deployment. */
  src?: string;
  src_not?: boolean;
}

function eventStatsQuery(f: EventStatsFilter) {
  return {
    start: f.start || undefined,
    end: f.end || undefined,
    kind: f.kind || undefined,
    action: f.action || undefined,
    severity: f.severity || undefined,
    node_id: f.node_id || undefined,
    matched: f.matched ?? undefined,
    q: f.q || undefined,
    regex: f.regex ? true : undefined,
    msg: f.msg || undefined,
    msg_regex: f.msg_regex ? true : undefined,
    msg_not: f.msg_not ? true : undefined,
    src: f.src || undefined,
    src_not: f.src_not ? true : undefined,
  };
}

/** Public client bootstrap config (no secrets). */
export interface ClientConfig {
  public_dashboard: boolean;
  auth_available: boolean;
  /** Whether an OIDC provider is enabled — drives the "Continue with SSO" button. */
  sso_enabled: boolean;
  /** Global default polling interval (seconds); per-profile overrides take precedence. */
  default_poll_interval_secs: number;
  /** Whether an LLM provider is configured and enabled (ADR-029) — gates the "Explain this
   *  incident" affordance so it is never offered on an installation that would 503. Optional so an
   *  older core (which omits the field) reads as off rather than as `undefined`. */
  rca_enabled?: boolean;
  /** Whether this deployment has a traffic-flow store (ADR-031) — decides which analyses may be
   *  *scheduled*, since the backend refuses a scheduled flow analysis with the tier off. Optional
   *  for the same reason as `rca_enabled`: an older core omits it and that must read as off. */
  flow_enabled?: boolean;
}

export const api = {
  /** Public bootstrap config: whether reads are open, login availability, default poll interval. */
  getConfig: (): Promise<ClientConfig> => apiGet('/api/v1/config'),

  /** Update the global default polling interval (seconds). ManageConfig-gated. */
  updateConfig: (body: { default_poll_interval_secs: number }): Promise<void> =>
    apiPut('/api/v1/config', { body }),

  /** The data-retention policy: the editable windows plus every row of the table (ADR-040). */
  getRetention: (): Promise<RetentionPolicy> => apiGet('/api/v1/settings/retention'),

  /** The WebUI address notifications link to (ADR-260); `url` is null when not set. */
  getWebuiUrl: (): Promise<WebuiUrl> => apiGet('/api/v1/settings/webui-url'),

  /** Set the WebUI address, or clear it with an empty string. ManageConfig-gated. */
  updateWebuiUrl: (body: WebuiUrl): Promise<void> => apiPut('/api/v1/settings/webui-url', { body }),

  /** The sFlow switch and how many pollers listen (ADR-278). */
  getSflow: (): Promise<ReceptionSettings> => apiGet('/api/v1/settings/sflow'),

  /** Open or close sFlow reception; the updater recreates the poller. ManageSystem-gated. */
  setSflow: (enabled: boolean): Promise<ReceptionAccepted> =>
    apiPut('/api/v1/settings/sflow', { body: { enabled } }),

  /** The NetFlow / IPFIX switch and how many pollers listen (ADR-278 Inc.2). */
  getNetflow: (): Promise<ReceptionSettings> => apiGet('/api/v1/settings/netflow'),

  /** Open or close NetFlow / IPFIX reception; the updater recreates the poller. ManageSystem-gated. */
  setNetflow: (enabled: boolean): Promise<ReceptionAccepted> =>
    apiPut('/api/v1/settings/netflow', { body: { enabled } }),

  /** Update the retention windows. ManageConfig-gated; applies without a restart. */
  updateRetention: (body: RetentionValues): Promise<void> =>
    apiPut('/api/v1/settings/retention', { body }),

  /** Whether every stored credential can still be decrypted with the loaded KEK (ADR-040). */
  getCredentialHealth: (): Promise<CredentialHealth> => apiGet('/api/v1/credentials/health'),

  /** Start making the file Settings ▸ Support downloads (ADR-297). Needs ManageSystem +
   *  ManageCredentials + ViewAudit. Core holds one file at a time, for thirty minutes. */
  startSupportFile: (body: SupportFileRequest): Promise<SupportFile> =>
    apiPost('/api/v1/system/support-files', { body }),

  /** How far it is, and what is in it once it is ready. 404 when core no longer holds it. */
  getSupportFile: (id: string): Promise<SupportFile> =>
    apiGet('/api/v1/system/support-files/{id}', { path: { id } }),

  downloadSupportFile: (id: string): Promise<Download> =>
    fetchBlob(
      `/api/v1/system/support-files/${encodeURIComponent(id)}/archive`,
      'support_file_failed',
    ),

  /** Stop making it, or drop the finished one. */
  discardSupportFile: (id: string): Promise<void> =>
    apiDelete('/api/v1/system/support-files/{id}', { path: { id } }),

  /** Send the finished file to the developers, sealed for them (ADR-300). Ask for the file to see
   *  whether it arrived; after a failure it can be sent again and is still one request. */
  sendSupportFile: (id: string, body: SupportSendRequest): Promise<SupportFile> =>
    apiPost('/api/v1/system/support-files/{id}/send', { path: { id }, body }),

  /** Ask GitHub to let core post one issue as the person at the screen. `github` in the answer has
   *  the code they enter there. */
  askSupportGithub: (id: string): Promise<SupportFile> =>
    apiPost('/api/v1/system/support-files/{id}/github', { path: { id } }),

  dropSupportGithub: (id: string): Promise<void> =>
    apiDelete('/api/v1/system/support-files/{id}/github', { path: { id } }),

  /** Post the issue again, after it failed. The file is not sent again. */
  postSupportIssue: (id: string): Promise<SupportFile> =>
    apiPost('/api/v1/system/support-files/{id}/issue', { path: { id } }),

  /** What was sent from here, and whether this deployment may send at all. */
  listSupportRequests: (): Promise<SupportRequests> => apiGet('/api/v1/system/support-requests'),

  /** What was said about one of them. Core asks the developers' server at this call only. */
  getSupportConversation: (id: string): Promise<SupportConversation> =>
    apiGet('/api/v1/system/support-requests/{id}', { path: { id } }),

  /** Write to the developers about it. Answers the conversation with the new message. */
  addSupportMessage: (id: string, text: string): Promise<SupportConversation> =>
    apiPost('/api/v1/system/support-requests/{id}/messages', { path: { id }, body: { text } }),

  /** This deployment's monitoring configuration as a portable bundle (ADR-040). Admin-only, and it
   *  carries no secrets. */
  exportConfigBundle: (): Promise<ConfigBundle> => apiGet('/api/v1/config/bundle'),

  /** Apply a bundle. Upsert only — nothing is deleted. With `dryRun` the whole import runs inside a
   *  transaction that is rolled back, so the report describes exactly what committing would do. */
  importConfigBundle: (bundle: ConfigBundle, opts?: { dryRun?: boolean }): Promise<ImportReport> =>
    apiPost('/api/v1/config/bundle', {
      query: { dry_run: opts?.dryRun },
      body: bundle,
    }),

  /** Latest reading for one node metric.
   *
   *  `rows: true` also returns each table row's latest value and name — the memory pools, CPUs or
   *  sensors a table metric has (ADR-143). */
  getNodeMetric: (
    nodeId: string,
    metric: string,
    opts?: { agg?: MetricAgg; rows?: boolean },
  ): Promise<MetricReading> =>
    apiGet('/api/v1/nodes/{node_id}/metrics/{metric}', {
      path: { node_id: nodeId, metric },
      query: { agg: opts?.agg, rows: opts?.rows },
    }),

  /** Time-series window for one node metric (defaults: last hour, 60s step).
   *
   *  `rate: true` returns the per-second rate of a counter instead of its stored values — the only
   *  honest way to chart one (ADR-012). The server refuses `rate` together with `agg`. `row` reads
   *  one table row's series by the key a `rows: true` read returned; it cannot be combined with
   *  `agg` either (ADR-143). */
  getNodeMetricRange: (
    nodeId: string,
    metric: string,
    opts?: {
      from?: number;
      to?: number;
      step?: number;
      agg?: MetricAgg;
      rate?: boolean;
      row?: number;
    },
  ): Promise<MetricRange> =>
    apiGet('/api/v1/nodes/{node_id}/metrics/{metric}/range', {
      path: { node_id: nodeId, metric },
      query: {
        from: opts?.from,
        to: opts?.to,
        step: opts?.step,
        agg: opts?.agg,
        rate: opts?.rate,
        row: opts?.row,
      },
    }),

  /** Every metric this node collects or has data for, with the status and dimension of each.
   *
   *  Read permission, unlike `listNodeCollection` — this returns names, kinds and status, never an
   *  OID. It is the only source that sees metrics with no collection item at all (reachability, the
   *  URL/DNS monitors, the neighbour count, extracted JSON values). */
  listNodeMetrics: (nodeId: string, opts?: { withinSecs?: number }): Promise<NodeMetricEntry[]> =>
    apiGet('/api/v1/nodes/{node_id}/metrics', {
      path: { node_id: nodeId },
      query: { within_secs: opts?.withinSecs },
    }),

  /** Fleet-wide Top-N for a metric: the highest-value nodes now (`agg: 'now'`, default) or by
   *  trailing-hour peak (`agg: 'max_1h'`). Powers the dashboard Top RTT/CPU/… widgets. */
  getTopMetrics: (
    metric: string,
    opts?: { agg?: MetricTopAgg; limit?: number },
  ): Promise<RankedNodes> =>
    apiGet('/api/v1/metrics/top', {
      query: { metric, agg: opts?.agg, limit: opts?.limit },
    }),

  /** Fleet-wide interface Top-N (busiest links / most errors). `metric` selects the dimension. */
  getInterfaceTop: (
    metric: InterfaceTopMetric,
    opts?: { agg?: MetricTopAgg; limit?: number },
  ): Promise<RankedInterfaces> =>
    apiGet('/api/v1/metrics/interface-top', {
      query: { metric, agg: opts?.agg, limit: opts?.limit },
    }),

  /** Interfaces whose throughput moved the most vs `window`s ago — `up` (spikes) / `down` (drops).
   *  `value` is the signed delta in bits/sec. */
  getInterfaceDelta: (
    direction: 'up' | 'down',
    opts?: { window?: number; limit?: number },
  ): Promise<RankedInterfaces> =>
    apiGet('/api/v1/metrics/interface-delta', {
      query: { direction, window: opts?.window, limit: opts?.limit },
    }),

  /** Resolve a batch of node ids → display names across the whole fleet (not just the first list
   *  page). Backs the shared `useEntityNames` resolver so a reference to any node — not only the
   *  first 100 — shows its name instead of a raw UUID (S12). Unresolved ids are omitted. */
  getNodeNames: (ids: string[]): Promise<NodeNameEntry[]> =>
    ids.length === 0 ? Promise.resolve([]) : apiPost('/api/v1/node-names', { body: { ids } }),

  /** Server-side node search for the node-picker typeahead (A-2): match name or address by
   *  case-insensitive substring, capped, so the picker never loads the whole inventory into the
   *  browser. Empty `q` returns the first page ordered by name. */
  searchNodes: (q: string, limit = 50): Promise<NodeSearchResult[]> =>
    apiGet('/api/v1/nodes/search', { query: { q: q || undefined, limit } }),

  /** A group's direct member nodes for the inventory tree's per-group lazy load (A-3). Pass a group
   *  id, or omit `group` for the ungrouped bucket. Fetched only when a group is on screen, so the
   *  tree never pulls the whole fleet up front. */
  getGroupNodes: (group: string | null): Promise<GroupNodesResult> =>
    apiGet('/api/v1/nodes/by-group', { query: { group: group || undefined } }),

  /** The direct members of SEVERAL folders in one request (ADR-125) — what the tree uses for the
   *  folders in its viewport, so a screenful is one round trip rather than one per folder.
   *
   *  🚨 **The caller must check `answered` before believing the rows.** A core older than the batch
   *  form ignores `groups=`, finds no `group=` either, and answers with the UNGROUPED bucket and a
   *  perfectly ordinary 200 — which, read as "the members of the folders you asked about", files
   *  every ungrouped node under all of them. `answered` is absent exactly then. */
  getGroupNodesBatch: (groups: string[]): Promise<GroupNodesResult> =>
    apiGet('/api/v1/nodes/by-group', { query: { groups: groups.join(',') } }),

  /** One keyset page of the inventory (for the virtualized node table). Pass the previous
   *  page's `next_cursor` to fetch the next page; `next_cursor: null` ⇒ last page. A non-empty
   *  `search` switches to server-side name/address search — a single capped page (no cursor) of
   *  full node summaries — so the Nodes tree's filter never full-loads the fleet client-side. */
  /** One page of the inventory. Any of `search` / `state` / `kind` / `pool` puts the endpoint into
   *  filter mode: a single capped page, no cursor, and `truncated` when matches were left out.
   *
   *  ⚠️ `state` / `kind` / `pool` are **comma-joined sets** since ADR-053 Inc.6, so they are typed
   *  `string` rather than the member unions — the value `ok,warning` is not a `NodeState`. The edge
   *  still rejects an unknown state or kind token (400), so this is looser typing here, not a looser
   *  contract there. */
  listNodesPage: (opts?: {
    cursor?: string;
    limit?: number;
    search?: string;
    state?: string;
    kind?: string;
    pool?: string;
    /** Comma-joined tags; a node matches when its effective tags hold any of them (ADR-265). */
    tag?: string;
    /** One exact IP address, compared as an address by the server (ADR-139 Inc.2). */
    address?: string;
  }): Promise<NodePage> =>
    apiGet('/api/v1/nodes', {
      query: {
        cursor: opts?.cursor || undefined,
        limit: opts?.limit,
        search: opts?.search || undefined,
        address: opts?.address || undefined,
        state: opts?.state || undefined,
        kind: opts?.kind || undefined,
        pool: opts?.pool || undefined,
        tag: opts?.tag || undefined,
      },
    }),

  /** Tags carried by the nodes the caller can see, with how many carry each, for the tree's tag
   *  filter (ADR-265). No text: the most carried. Text: the tags holding it, prefixes first. */
  suggestNodeTags: (q: string, limit: number, chosen: string): Promise<TagSuggestions> =>
    apiGet('/api/v1/nodes/tag-suggestions', {
      query: { q: q || undefined, limit, chosen: chosen || undefined },
    }),

  /** Create a node. Optional profile/credential/parent bindings + descriptive maker/model. */
  createNode: (body: {
    name: string;
    address: string;
    pool?: string;
    profile_id?: string;
    credential_id?: string;
    parent_id?: string;
    vendor?: string;
    model?: string;
  }): Promise<{ id: string }> => apiPost('/api/v1/nodes', { body }),

  /** Create a URL monitor in one call: a node bound to the built-in URL/HTTP profile plus its
   *  URL-check config. Only `url`+`name` are required; the rest default server-side. */
  createUrlMonitor: (body: {
    name: string;
    parent_id?: string;
    pool?: string;
    url: string;
    method?: 'GET' | 'HEAD' | 'POST';
    expected_status?: UrlCheckConfig['expected_status'];
    verify_tls?: boolean;
    follow_redirects?: boolean;
    timeout_ms?: number;
  }): Promise<{ id: string }> => apiPost('/api/v1/url-monitors', { body }),

  /** A node's URL-monitor config, or `null` if it isn't a URL monitor (404 → null). */
  getUrlCheck: async (id: string): Promise<UrlCheckConfig | null> => {
    try {
      return await apiGet('/api/v1/nodes/{node_id}/url-check', { path: { node_id: id } });
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },

  /** Create or replace a node's URL-monitor config (the node must already exist). */
  setUrlCheck: (id: string, body: UrlCheckConfig): Promise<void> =>
    apiPut('/api/v1/nodes/{node_id}/url-check', { path: { node_id: id }, body }),

  /** Remove a node's URL-monitor config (the node itself is untouched). */
  deleteUrlCheck: (id: string): Promise<void> =>
    apiDelete('/api/v1/nodes/{node_id}/url-check', { path: { node_id: id } }),

  // ── DNS name-resolution monitoring (ADR-033) ──────────────────────────────────────
  /** Create a DNS monitor in one call: a node bound to the built-in DNS profile plus its
   *  DNS-check config. Only `name` (node) + `name` (DNS) are required; the rest default. */
  createDnsMonitor: (body: {
    /** Display name for the node. */
    name: string;
    /** The DNS name to resolve (separate from the node's label). */
    dns_name: string;
    parent_id?: string;
    pool?: string;
    record_type?: DnsRecordType;
    resolver?: string;
    resolver_port?: number;
    max_depth?: number;
    timeout_ms?: number;
  }): Promise<{ id: string }> => apiPost('/api/v1/dns-monitors', { body }),

  /** A node's DNS-monitor config, or `null` if it isn't a DNS monitor (404 → null). */
  getDnsCheck: async (id: string): Promise<DnsCheckConfig | null> => {
    try {
      return await apiGet('/api/v1/nodes/{node_id}/dns-check', { path: { node_id: id } });
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },

  /** Create or replace a node's DNS-monitor config (the node must already exist). */
  setDnsCheck: (id: string, body: DnsCheckConfig): Promise<void> =>
    apiPut('/api/v1/nodes/{node_id}/dns-check', { path: { node_id: id }, body }),

  /** Remove a node's DNS-monitor config (the node and its recorded chains are untouched). */
  deleteDnsCheck: (id: string): Promise<void> =>
    apiDelete('/api/v1/nodes/{node_id}/dns-check', { path: { node_id: id } }),

  /** The node's current resolution chain, or `null` if nothing has been observed yet. */
  getDnsChain: async (id: string): Promise<DnsChainCurrent | null> => {
    try {
      return await apiGet('/api/v1/nodes/{node_id}/dns-chain', { path: { node_id: id } });
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },

  /** A keyset page of the node's resolution-change history, newest first. */
  listDnsChainHistory: (
    id: string,
    opts: { limit?: number; beforeAt?: string; beforeId?: number } = {},
  ): Promise<DnsChainHistoryPage> => {
    // Both cursor halves or neither — the server rejects a half-specified cursor.
    const cursor = opts.beforeAt != null && opts.beforeId != null;
    return apiGet('/api/v1/nodes/{node_id}/dns-chain/history', {
      path: { node_id: id },
      query: {
        limit: opts.limit,
        before_at: cursor ? opts.beforeAt : undefined,
        before_id: cursor ? opts.beforeId : undefined,
      },
    });
  },

  // ── CDP/LLDP adjacency (ADR-038) ───────────────────────────────────────────────────
  /** The node's current neighbours, or `null` if no walk has recorded anything yet.
   *
   *  `null` is not the same as an empty set: the empty set means the device was walked and reports
   *  no neighbours, which is a real answer worth showing. */
  getNeighbors: async (id: string): Promise<CurrentNeighbors | null> => {
    try {
      return await apiGet('/api/v1/nodes/{node_id}/neighbors', { path: { node_id: id } });
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },

  /** A keyset page of the node's adjacency-change history, newest first. */
  listNeighborHistory: (
    id: string,
    opts: { limit?: number; beforeAt?: string; beforeId?: number } = {},
  ): Promise<NeighborHistoryPage> => {
    // Both cursor halves or neither — the server rejects a half-specified cursor.
    const cursor = opts.beforeAt != null && opts.beforeId != null;
    return apiGet('/api/v1/nodes/{node_id}/neighbors/history', {
      path: { node_id: id },
      query: {
        limit: opts.limit,
        before_at: cursor ? opts.beforeAt : undefined,
        before_id: cursor ? opts.beforeId : undefined,
      },
    });
  },

  /** Whether this deployment collects adjacency, how often, and the accepted cadence range. */
  getNeighborSettings: (): Promise<NeighborConfig> => apiGet('/api/v1/settings/neighbors'),

  /** Change whether and how often the discovery walks run (applies from the next sweep).
   *
   *  Every walk's pair is sent, not just the edited one: the server reads an absent field as "leave
   *  it", which is what keeps an older client from switching a walk it has never heard of off — and
   *  what would make this client's saves half-apply if it sent a subset. */
  setNeighborSettings: (body: DiscoverySettingsBody): Promise<void> =>
    apiPut('/api/v1/settings/neighbors', { body }),

  // ── Endpoints seen on the network (ADR-043 Increment 3) ───────────────────────────
  /** Addresses monitored routers have resolved on the wire that Yagra does **not** monitor.
   *
   *  Empty unless ARP discovery is enabled (Settings ▸ Monitoring settings ▸ Discovery walks). Check
   *  `summary.truncated_nodes`: above zero, at least one router's cache exceeded its row budget and
   *  the list is a sample rather than the whole segment. */
  listDiscoveredEndpoints: (
    opts: {
      limit?: number;
      viaNode?: string;
      includePromoted?: boolean;
      beforeLastSeen?: string;
      beforeId?: string;
    } = {},
  ): Promise<DiscoveredEndpointPage> => {
    // Both halves of the cursor or neither — the server refuses a half-specified one rather than
    // ignoring it, so sending one half would be a 400 rather than a silent restart from page one.
    const cursor = opts.beforeLastSeen && opts.beforeId;
    return apiGet('/api/v1/discovered-endpoints', {
      query: {
        limit: opts.limit,
        via_node: opts.viaNode,
        include_promoted: opts.includePromoted,
        before_last_seen: cursor ? opts.beforeLastSeen : undefined,
        before_id: cursor ? opts.beforeId : undefined,
      },
    });
  },

  /** Which switch port a host is behind (ADR-303). `address` is a whole IP or MAC address. */
  locateHost: (address: string): Promise<HostLocation> =>
    apiGet('/api/v1/host-location', { query: { address } }),

  /**
   * Access points reported by the wireless controllers Yagra monitors, ordered by name (ADR-064).
   * Pass `controllerNodeId` for one controller's APs; the page then also carries that controller's
   * inventory summary. Page with `after` taken from `next`.
   */
  listWirelessAps: (
    opts: {
      controllerNodeId?: string;
      state?: WlanApState;
      search?: string;
      limit?: number;
      after?: { key: string; ap_id: string };
    } = {},
  ): Promise<WirelessApPage> =>
    apiGet('/api/v1/wireless/aps', {
      query: {
        controller_node_id: opts.controllerNodeId,
        state: opts.state,
        search: opts.search,
        limit: opts.limit,
        after_key: opts.after?.key,
        after_id: opts.after?.ap_id,
      },
    }),

  /** Set how a wireless controller's access points are imported as nodes (ADR-064). */
  setWirelessController: (
    nodeId: string,
    body: { import_aps: boolean; max_aps?: number; ap_group_id?: string | null },
  ): Promise<WirelessControllerSummary> =>
    apiPut('/api/v1/nodes/{node_id}/wireless-controller', { path: { node_id: nodeId }, body }),

  /** Import one access point as a node now. `409` ⇒ it already is one, or no controller reports it. */
  importWirelessAp: (apId: string): Promise<{ id: string }> =>
    apiPost('/api/v1/wireless/aps/{ap_id}/import', { path: { ap_id: apId } }),

  /** Promote a discovered endpoint to a monitored node. `409` ⇒ the address became a node already. */
  importDiscoveredEndpoint: (
    id: string,
    body: {
      name?: string;
      profile_id?: string | null;
      credential_id?: string | null;
      /** Maker and model a Detect classified (ADR-179 Inc.2); omitted when nothing was probed. */
      vendor?: string;
      model?: string;
      /** The folder, or the fallback when filing by range finds none (ADR-179 Inc.8). Omitted:
       *  the tree root. */
      group_id?: string;
      /** File into the folder whose IP range holds the address, as the range-scan import does. */
      file_by_prefix?: boolean;
    },
  ): Promise<ImportResult> =>
    apiPost('/api/v1/discovered-endpoints/{id}/import', { path: { id }, body }),

  /** Detect one endpoint's profile and credential (ADR-179 Inc.2): a one-address range scan, sent
   *  through the observing node's pool. Read the answer with `getDiscoveryScan(scan_id)`. */
  probeDiscoveredEndpoint: (id: string, credentialIds: string[]) =>
    apiPost('/api/v1/discovered-endpoints/{id}/probe', { path: { id }, body: { credential_ids: credentialIds } }),

  // ── Cloud-managed devices (ADR-299) ────────────────────────────────────────────────
  listCloudProviders: (): Promise<CloudProviderInfo[]> => apiGet('/api/v1/cloud/providers'),
  listCloudOrgs: (): Promise<CloudOrg[]> => apiGet('/api/v1/cloud/orgs'),

  /** The organizations a token can read, or the one `org_id` names. Stores nothing. */
  discoverCloudOrgs: (body: {
    provider: CloudProvider;
    api_host: string;
    token?: string;
    credential_id?: string;
    org_id?: string;
  }): Promise<CloudOrgOption[]> => apiPost('/api/v1/cloud/orgs/discover', { body }),

  createCloudOrgs: (body: {
    provider: CloudProvider;
    api_host: string;
    token?: string;
    credential_id?: string;
    org_ids: string[];
  }) => apiPost('/api/v1/cloud/orgs', { body }),

  updateCloudOrg: (
    id: string,
    // Only what the operator changed: the rest may have changed since the page was read.
    body: Partial<
      Pick<
        CloudOrg,
        'enabled' | 'interval_secs' | 'import_devices' | 'file_by_prefix'
      >
    >,
  ): Promise<void> =>
    apiPut('/api/v1/cloud/orgs/{id}', { path: { id }, body }),

  /** What deleting the organization would take and leave. */
  getCloudOrgRemoval: (id: string): Promise<OrgRemovalPreview> =>
    apiGet('/api/v1/cloud/orgs/{id}/removal', { path: { id } }),

  deleteCloudOrg: (id: string): Promise<void> =>
    apiDelete('/api/v1/cloud/orgs/{id}', { path: { id } }),

  /** Ask for a sync now. Rejects with 409 while the organization is paused. */
  syncCloudOrg: (id: string): Promise<unknown> =>
    apiPost('/api/v1/cloud/orgs/{id}/sync', { path: { id } }),

  listCloudDevices: (id: string): Promise<CloudDevice[]> =>
    apiGet('/api/v1/cloud/orgs/{id}/devices', { path: { id } }),

  // ── Cisco Meraki (read-only Dashboard API monitoring) ──────────────────────────────
  /** List the orgs an API key can access (nothing is persisted). Read-only.
   *
   *  The key is either typed (`api_key`) or one already stored (`credential_id`) — exactly one. The
   *  server refuses both (`400 invalid_request`) and neither (`400 invalid_api_key`); the dialog
   *  builds the body through `merakiAddOrg.ts::keyFields`, which cannot produce either. */
  merakiDiscover: (body: {
    api_key?: string;
    credential_id?: string;
    base_url?: string;
  }): Promise<MerakiOrgOption[]> => apiPost('/api/v1/meraki/orgs/discover', { body }),

  /** The configured Meraki organizations. */
  listMerakiOrgs: (): Promise<MerakiOrg[]> => apiGet('/api/v1/meraki/orgs'),

  /** Onboard one or more orgs under a shared read-only key — the same exactly-one rule as
   *  `merakiDiscover`. With `credential_id` no new credential is sealed: the new organizations
   *  share the stored one. An organization monitored already is skipped and counted in
   *  `already_added` rather than refused. */
  createMerakiOrgs: (body: {
    api_key?: string;
    credential_id?: string;
    base_url?: string;
    org_ids: string[];
  }): Promise<MerakiCreated> => apiPost('/api/v1/meraki/orgs', { body }),

  /** What deleting the org would take and leave. */
  getMerakiOrgRemoval: (id: string): Promise<OrgRemovalPreview> =>
    apiGet('/api/v1/meraki/orgs/{id}/removal', { path: { id } }),

  /** Delete an org: its device nodes, its config, and its folders left empty. */
  deleteMerakiOrg: (id: string): Promise<void> =>
    apiDelete('/api/v1/meraki/orgs/{id}', { path: { id } }),

  /** Enable/disable an org (pause collection without losing config). */
  setMerakiOrgEnabled: (id: string, enabled: boolean): Promise<void> =>
    apiPut('/api/v1/meraki/orgs/{id}/enabled', { path: { id }, body: { enabled } }),

  /** Update an org's per-tier cadence, enabled tiers, and rate budget. */
  setMerakiOrgCadence: (
    id: string,
    body: {
      availability_secs: number;
      uplink_secs: number;
      traffic_secs: number;
      inventory_secs: number;
      /** Optional on the wire: left out, the stored interval stays (ADR-167). */
      switch_ports_secs?: number;
      /** Optional on the wire, for the same reason (ADR-168). */
      wireless_secs?: number;
      enabled_tiers: string[];
      target_rps: number;
    },
  ): Promise<void> => apiPut('/api/v1/meraki/orgs/{id}/cadence', { path: { id }, body }),

  /** The org's networks with their monitored (watch/skip) flag. */
  listMerakiNetworks: (id: string): Promise<MerakiNetwork[]> =>
    apiGet('/api/v1/meraki/orgs/{id}/networks', { path: { id } }),

  /** Set the monitored flag for a set of the org's networks. */
  setMerakiNetworksMonitored: (
    id: string,
    network_ids: string[],
    monitored: boolean,
  ): Promise<void> =>
    apiPut('/api/v1/meraki/orgs/{id}/networks', { path: { id }, body: { network_ids, monitored } }),

  /** Set how an org's devices become nodes: whether every sync imports the newly listed ones (and
   *  watches newly found networks), and whether an imported device is filed by IP range. */
  setMerakiImportSettings: (
    id: string,
    body: { import_devices: boolean; file_by_prefix: boolean },
  ): Promise<void> =>
    apiPut('/api/v1/meraki/orgs/{id}/import-settings', { path: { id }, body }),

  /** Ask for the whole org to be read again now (ADR-164 decision 32). Answers 202 at once: the read
   *  runs in the background for minutes and the org shows it as `full_sync`; how it ended is the
   *  org's `last_sync_*`. Rejects with 409 while the org or Meraki polling is paused. */
  syncMerakiOrg: (id: string): Promise<MerakiFullSync> =>
    apiPost('/api/v1/meraki/orgs/{id}/sync', { path: { id } }),

  /** Every device the last successful sync found in an org, monitored or not, with its state.
   *  Served from the database; it never calls the Dashboard API. */
  listMerakiDevices: (id: string): Promise<MerakiDevice[]> =>
    apiGet('/api/v1/meraki/orgs/{id}/devices', { path: { id } }),

  /** Import selected devices as nodes (atomic). The answer says how many went where.
   *
   *  ⚠️ `file_by_prefix` absent means "the organization's own setting" — what its page shows and
   *  the periodic sync uses. The organization's page therefore never sends it: a second answer
   *  here would let a manual import file differently from the automatic one beside it. */
  importMerakiDevices: (body: {
    org_uuid: string;
    monitored_network_ids?: string[];
    /** Serials only: the server reads every other fact from its inventory (ADR-164 decision 39). */
    devices: { serial: string }[];
    file_by_prefix?: boolean;
  }): Promise<MerakiImported> => apiPost('/api/v1/meraki/import', { body }),

  /** Read the global Meraki polling kill switch. */
  getMerakiPolling: (): Promise<{ enabled: boolean }> => apiGet('/api/v1/meraki/polling'),

  /** Set the global Meraki polling kill switch (safeguard: instantly halt all Meraki polling). */
  setMerakiPolling: (enabled: boolean): Promise<void> =>
    apiPut('/api/v1/meraki/polling', { body: { enabled } }),

  // ── NetBox (ADR-100 Inc.1) ───────────────────────────────────────────────
  // Read-only against NetBox; these are Yagra's own configuration for it.
  // ⚠️ No response here ever carries the API token — see `NetboxServerView`'s doc in Rust.

  /** Every configured NetBox deployment, with its last sync result. */
  listNetboxServers: (): Promise<NetboxServer[]> => apiGet('/api/v1/netbox/servers'),

  /** Register a NetBox deployment. The token is sealed server-side and never returned. */
  createNetboxServer: (body: {
    name: string;
    base_url: string;
    token: string;
    ca_cert_pem?: string | null;
    sync_interval_secs?: number;
    site_id_field?: string | null;
  }): Promise<{ id: string }> => apiPost('/api/v1/netbox/servers', { body }),

  /** Update one. `token` omitted keeps the sealed one; `ca_cert_pem` omitted keeps the stored CA
   *  and `null` clears it — the three-state the settings form needs to round-trip without the
   *  browser ever holding either. */
  updateNetboxServer: (
    id: string,
    body: {
      name: string;
      base_url: string;
      token?: string;
      ca_cert_pem?: string | null;
      enabled: boolean;
      sync_interval_secs?: number;
      // ⚠️ Two-state, and this is a full-document PUT: omit it and the setting is cleared.
      site_id_field?: string | null;
    },
  ): Promise<void> => apiPut('/api/v1/netbox/servers/{id}', { path: { id }, body }),

  /** Forget a NetBox deployment. The folders it created are kept. */
  deleteNetboxServer: (id: string): Promise<void> =>
    apiDelete('/api/v1/netbox/servers/{id}', { path: { id } }),

  /** Probe a NetBox before saving it. `reachable` and `authenticated` are separate answers —
   *  a single failure cannot tell "wrong address" from "wrong token". */
  testNetboxConnection: (body: {
    base_url: string;
    token: string;
    ca_cert_pem?: string | null;
  }): Promise<NetboxTestResult> => apiPost('/api/v1/netbox/test', { body }),

  /** Ask for one server to be synced now, rather than waiting for its cadence. Answers 202 at
   *  once; the leader's loop runs it (ADR-172 decision 1), and the server row says how it went. */
  syncNetboxServer: (id: string): Promise<NetboxSyncView> =>
    apiPost('/api/v1/netbox/servers/{id}/sync', { path: { id } }),

  /** The site-code sources a **saved** server's NetBox offers.
   *
   *  Separate from `testNetboxConnection` — which answers the same question — because the two
   *  moments have different inputs: the add form holds a token, the edit form never does (it is
   *  sealed and never returned), so only this route can ask on its behalf. */
  netboxSiteFields: (id: string): Promise<NetboxSiteIdFields> =>
    apiGet('/api/v1/netbox/servers/{id}/site-fields', { path: { id } }),

  // ── Yagra Census (ADR-286 Inc.1) ─────────────────────────────────────────
  // Read-only against Census. No response carries the token, only whether one is stored.

  /** Every configured Census deployment, with its last sync result. */
  listCensusServers: (): Promise<CensusServer[]> => apiGet('/api/v1/census/servers'),

  /** Register a Census deployment. The token is optional; when sent it is sealed, never returned. */
  createCensusServer: (body: {
    name: string;
    base_url: string;
    token?: string | null;
    ca_cert_pem?: string | null;
    sync_interval_secs?: number;
    folder_depth?: CensusFolderDepth;
    site_code_prefix?: boolean;
  }): Promise<{ id: string }> => apiPost('/api/v1/census/servers', { body }),

  /** Update one — a full-document PUT. `token` omitted keeps the sealed one, `remove_token` drops it.
   *  ⚠️ A shallower `folder_depth` removes the folders below it; ask `censusDepthPreview` first. */
  updateCensusServer: (
    id: string,
    body: {
      name: string;
      base_url: string;
      token?: string;
      remove_token?: boolean;
      ca_cert_pem?: string | null;
      enabled: boolean;
      sync_interval_secs?: number;
      folder_depth: CensusFolderDepth;
      site_code_prefix: boolean;
    },
  ): Promise<CensusDepthRemoval> => apiPut('/api/v1/census/servers/{id}', { path: { id }, body }),

  /** What saving `folder_depth` would remove from this server's folders. */
  censusDepthPreview: (id: string, folder_depth: CensusFolderDepth): Promise<CensusDepthRemoval> =>
    apiGet('/api/v1/census/servers/{id}/depth-preview', { path: { id }, query: { folder_depth } }),

  /** Forget a Census deployment. Its folders are kept; the IP ranges it wrote go with it. */
  deleteCensusServer: (id: string): Promise<void> =>
    apiDelete('/api/v1/census/servers/{id}', { path: { id } }),

  /** Probe a Census before saving it. */
  testCensusConnection: (body: {
    base_url: string;
    token?: string | null;
    ca_cert_pem?: string | null;
  }): Promise<CensusTestResult> => apiPost('/api/v1/census/test', { body }),

  /** Ask for one server to be synced now; the leader's loop runs it. */
  syncCensusServer: (id: string): Promise<CensusSyncView> =>
    apiPost('/api/v1/census/servers/{id}/sync', { path: { id } }),

  /** One node's live status: rolled-up display state + active alerts attributed to it. */
  getNodeStatus: (id: string): Promise<NodeStatus> =>
    apiGet('/api/v1/nodes/{node_id}/status', { path: { node_id: id } }),

  /** A node's config backup (ADR-210): configuration, whether it is fetched, the login being tried
   *  or that works, the latest attempts. */
  getConfigBackup: (id: string): Promise<ConfigBackupView> =>
    apiGet('/api/v1/nodes/{node_id}/config-backup', { path: { node_id: id } }),

  /** Save a node's config-backup configuration; oxidized re-reads its node list right after.
   *  `login_order` null means every CLI login in the try order. */
  putConfigBackup: (
    id: string,
    body: {
      enabled: boolean;
      login_order: string[] | null;
      input: BackupInput;
      login_protocols: LoginProtocol[];
      model_override: string | null;
      scan_mode: ScanMode;
    },
  ): Promise<void> =>
    apiPut('/api/v1/nodes/{node_id}/config-backup', { path: { node_id: id }, body }),

  /** The stored versions of a node's configuration, newest first. */
  listConfigVersions: (id: string): Promise<ConfigVersion[]> =>
    apiGet('/api/v1/nodes/{node_id}/config-backup/versions', { path: { node_id: id } }),

  /** The newest `pages` pages of a node's login attempts, read as one list. */
  listConfigAttempts: async (id: string, pages: number): Promise<ConfigAttemptLog> => {
    const attempts: AttemptView[] = [];
    let next: { before_at: string; before_id: number } | null | undefined;
    for (let i = 0; i < pages && next !== null; i += 1) {
      const page = await apiGet('/api/v1/nodes/{node_id}/config-backup/attempts', {
        path: { node_id: id },
        query: { ...next },
      });
      attempts.push(...page.attempts);
      next = page.next ?? null;
    }
    return { attempts, more: !!next };
  },

  /** One version's text (ManageConfig). */
  getConfigVersion: (id: string, oid: string): Promise<ConfigText> =>
    apiGet('/api/v1/nodes/{node_id}/config-backup/versions/{oid}', {
      path: { node_id: id, oid },
    }),

  /** Two versions compared line by line (ManageConfig). */
  diffConfigVersions: (id: string, from: string, to: string): Promise<ConfigDiff> =>
    apiGet('/api/v1/nodes/{node_id}/config-backup/diff', {
      path: { node_id: id },
      query: { from, to },
    }),

  /** Ask the bundled oxidized to fetch the node now with its next login, at once — a press is not
   *  held back by the lockout limits. A 409 means a fetch is already out. */
  fetchConfigNow: (id: string): Promise<void> =>
    apiPost('/api/v1/nodes/{node_id}/config-backup/fetch', { path: { node_id: id } }),

  /** Fetch a node now and save its running configuration as its startup configuration right
   *  after the fetch succeeds (ADR-222). */
  saveConfigNow: (id: string): Promise<{ id: string }> =>
    apiPost('/api/v1/nodes/{node_id}/config-backup/save', { path: { node_id: id } }),

  /** The startup configuration one save replaced. */
  getConfigSaveStartup: (id: string, save: string): Promise<{ text: string }> =>
    apiGet('/api/v1/nodes/{node_id}/config-backup/saves/{save_id}/startup', {
      path: { node_id: id, save_id: save },
    }),

  /** What the device printed the last time running and startup were compared and differed
   *  (ADR-222 Inc.9). */
  getConfigUnsaved: (id: string): Promise<{ since: string; checked_at: string; text: string }> =>
    apiGet('/api/v1/nodes/{node_id}/config-backup/unsaved', { path: { node_id: id } }),

  /** Cut the fetch that is out for a node; it is recorded as unreachable (ADR-210 stage 5). */
  cancelConfigFetch: (id: string): Promise<void> =>
    apiPost('/api/v1/nodes/{node_id}/config-backup/cancel', { path: { node_id: id } }),

  /** Forget the login that works and try the node's logins again from the top of its order. */
  rescanConfigLogins: (id: string): Promise<void> =>
    apiPost('/api/v1/nodes/{node_id}/config-backup/rescan', { path: { node_id: id } }),

  /** The nodes in `state` the caller can see: `on` (the default) is every node switched on for
   *  config backup — the tree's marks; Nodes ▸ Config backups asks for `all` (ADR-224). */
  listConfigBackups: (state?: ConfigBackupListState): Promise<ConfigBackupRow[]> =>
    apiGet('/api/v1/config-backups', { query: { state } }),

  /** Where the nodes named, or every node under a folder, stand before they are switched on
   *  (ADR-224 decision 11). Writes nothing. */
  planConfigBackups: (body: { node_ids: string[] } | { group_id: string }): Promise<ConfigBackupPlan> =>
    apiPost('/api/v1/config-backups/plan', { body }),

  /** Switch many nodes on or off at once (ADR-224). `input` is how a node with no settings yet is
   *  reached; a node with settings keeps its own. `models` names one for a node none is known for. */
  switchConfigBackups: (body: {
    node_ids: string[];
    enabled: boolean;
    input?: BackupInput;
    login_order?: string[] | null;
    login_protocols?: LoginProtocol[];
    models?: Record<string, string>;
    /** Switch automatic save on too, where the model can be saved (ADR-222 Inc.13). */
    auto_save?: boolean;
  }): Promise<ConfigBackupSwitchResult> => apiPost('/api/v1/config-backups/switch', { body }),

  /** Fetch many nodes' configuration now, a few at a time (ADR-222 Inc.14). `not_ready` names those
   *  with no login known to work, or no poller. */
  fetchConfigBackups: (body: { node_ids: string[] }): Promise<ConfigBackupFetchResult> =>
    apiPost('/api/v1/config-backups/fetch', { body }),

  /** Try the next login of nodes still looking for one, without waiting for the lockout limits
   *  (ADR-240 decision 18). */
  tryConfigLogins: (body: { node_ids: string[] }) => apiPost('/api/v1/config-backups/try-now', { body }),

  /** The nodes whose newest configuration holds the words in one line (ADR-301). Changes nothing;
   *  a POST so the words stay out of the web server's log. */
  searchConfigs: (body: { query: string }): Promise<ConfigSearchResult> =>
    apiPost('/api/v1/config-backups/search', { body }),

  /** The saved checks over every backed-up configuration, each with its counts (ADR-301). */
  listConfigRules: (): Promise<ConfigRuleView[]> =>
    apiGet('/api/v1/config-rules') as Promise<ConfigRuleView[]>,

  createConfigRule: (body: ConfigRuleInput): Promise<{ id: string }> =>
    apiPost('/api/v1/config-rules', { body }),

  updateConfigRule: (id: string, body: ConfigRuleInput): Promise<void> =>
    apiPut('/api/v1/config-rules/{id}', { path: { id }, body }),

  deleteConfigRule: (id: string): Promise<void> =>
    apiDelete('/api/v1/config-rules/{id}', { path: { id } }),

  /** How the fleet would stand under a rule not saved yet. Changes nothing. */
  tryConfigRule: (
    body: Omit<ConfigRuleInput, 'name' | 'enabled' | 'severity'>,
  ): Promise<ConfigRuleCounts> => apiPost('/api/v1/config-rules/test', { body }),

  /** The nodes that do not meet one rule, with the lines. */
  listConfigRuleViolations: (id: string): Promise<ConfigRuleViolations> =>
    apiGet('/api/v1/config-rules/{id}/violations', { path: { id } }),

  /** The rules one node does not meet. */
  listNodeConfigRules: (nodeId: string): Promise<NodeConfigRule[]> =>
    apiGet('/api/v1/nodes/{node_id}/config-rules', {
      path: { node_id: nodeId },
    }) as Promise<NodeConfigRule[]>,

  /** When config backups are fetched, and where the latest run stands (ADR-210 stage 6). */
  getConfigBackupSchedule: (): Promise<ConfigBackupScheduleView> =>
    apiGet('/api/v1/config-backup-schedule'),

  /** Switch automatic save on or off for many nodes at once (ADR-222 Inc.11). Only a node backed
   *  up now, whose model Yagra can save, is switched on. */
  switchConfigAutoSave: (body: { node_ids: string[]; enabled: boolean }): Promise<ConfigAutoSaveSwitchResult> =>
    apiPost('/api/v1/config-backups/auto-save', { body }),

  /** Save these devices' running configuration to startup, each behind its own fetch (ADR-222
   *  Inc.15). */
  saveConfigBackups: (body: { node_ids: string[] }) => apiPost('/api/v1/config-backups/save', { body }),

  /** Save each of these once at its next fetch, to show that automatic save works (ADR-222
   *  Inc.13). Only nodes it is on for. */
  testConfigAutoSave: (body: { node_ids: string[] }) =>
    apiPost('/api/v1/config-backups/auto-save/test', { body }),

  /** Whether MCP's get_node_config may hand configuration text to AI clients (ADR-210 stage 10). */
  putConfigMcpText: (body: { enabled: boolean }) =>
    apiPut('/api/v1/config-mcp-settings', { body }),

  /** Change the daily start time (UTC) and how many nodes are fetched at once. */
  putConfigBackupSchedule: (body: ConfigBackupScheduleBody): Promise<ConfigBackupScheduleView> =>
    apiPut('/api/v1/config-backup-schedule', { body }),

  /** Where config backups are pushed (ADR-210 stage 4), for the administrator who sets it. Never
   *  its token or private key. */
  getConfigBackupRemote: (): Promise<RemoteView> => apiGet('/api/v1/config-backup-remote'),

  /** Set or replace the destination. An omitted token keeps the sealed one; an SSH destination
   *  gets a key made by the server, whose public half comes back. */
  putConfigBackupRemote: (body: {
    url: string;
    branch: string | null;
    auth: GitAuth;
    username?: string;
    token?: string;
  }): Promise<RemoteView> => apiPut('/api/v1/config-backup-remote', { body }),

  /** Stop pushing, and delete the sealed credential. */
  deleteConfigBackupRemote: (): Promise<void> => apiDelete('/api/v1/config-backup-remote'),

  /** Replace the SSH key with a new one; the new public half must be registered. */
  newConfigBackupRemoteKey: (): Promise<RemoteView> =>
    apiPost('/api/v1/config-backup-remote/ssh-key'),

  /** Forget the destination's host keys, so the next push learns them again. */
  forgetConfigBackupRemoteHostKeys: (): Promise<void> =>
    apiDelete('/api/v1/config-backup-remote/host-keys'),

  /** Ask the destination, from core, whether a push would get in. Changes nothing. */
  testConfigBackupRemote: (): Promise<{ result: RemoteTestResult }> =>
    apiPost('/api/v1/config-backup-remote/test'),

  /** Whether config backups are reaching their Git destination. */
  getConfigBackupRemoteStatus: (): Promise<PushStatusView> =>
    apiGet('/api/v1/config-backup-remote/status'),

  /** One node's config detail incl. bindings (profile/credential/parent). */
  getNode: (id: string): Promise<NodeDetail> =>
    apiGet('/api/v1/nodes/{node_id}', { path: { node_id: id } }),

  /** Interfaces discovered on a node, with query-time utilization. Empty in skeleton mode. */
  listNodeInterfaces: (id: string): Promise<InterfaceRow[]> =>
    apiGet('/api/v1/nodes/{node_id}/interfaces', { path: { node_id: id } }),

  /** A node's VLANs by name, with their gateways (ADR-257). */
  listNodeVlans: (id: string): Promise<NodeVlan[]> =>
    apiGet('/api/v1/nodes/{node_id}/vlans', { path: { node_id: id } }),

  /** Per-interface throughput + error time-series for the detail charts (defaults: last hour). */
  getInterfaceSeries: (
    nodeId: string,
    ifindex: number,
    opts?: { from?: number; to?: number; step?: number },
  ): Promise<InterfaceSeries> =>
    apiGet('/api/v1/nodes/{node_id}/interfaces/{ifindex}/series', {
      path: { node_id: nodeId, ifindex },
      query: { from: opts?.from, to: opts?.to, step: opts?.step },
    }),

  /** Every threshold rule that reaches one port, from any scope level, each flagged with
   *  whether it is in force (ADR-076 decision 11).
   *
   *  Not a filter over `listThresholds`: which rules reach a port depends on the node's profile,
   *  tag values and folder chain resolved against the ruleset, which only the server can do — and
   *  a list of the port's *own* rules would report nothing about a port governed from the node or
   *  fleet level, which is the common case. */
  listInterfaceThresholds: (nodeId: string, ifindex: number): Promise<MatchingThreshold[]> =>
    apiGet('/api/v1/nodes/{node_id}/interfaces/{ifindex}/thresholds', {
      path: { node_id: nodeId, ifindex },
    }),

  /** The threshold rules on a node's node-wide metrics that reach it, each flagged with whether
   *  it is in force (ADR-229). Per-interface metrics are answered per port above. */
  listNodeThresholds: (nodeId: string): Promise<MatchingThreshold[]> =>
    apiGet('/api/v1/nodes/{node_id}/thresholds', { path: { node_id: nodeId } }),

  /** Delete a node. */
  deleteNode: (id: string): Promise<void> =>
    apiDelete('/api/v1/nodes/{node_id}', { path: { node_id: id } }),

  /** Trigger an immediate poll of a node (ICMP + its configured SNMP set), bypassing the
   *  scheduler interval. Returns how many jobs were dispatched and the pool they went to;
   *  results arrive asynchronously on the normal path, so the caller refreshes its readings
   *  shortly after. `pool` is the node's *effective* pool, which may be inherited from its
   *  folder rather than set on the node itself. */
  pollNode: (id: string): Promise<{ dispatched: number; node_id: string; pool: string }> =>
    apiPost('/api/v1/nodes/{node_id}/poll', { path: { node_id: id } }),

  /** Set or clear a node's device-profile + bound credential and its maker/model. The node-edit
   *  UI loads the current values and resends them, so an unchanged field is preserved.
   *
   *  `pool` is deliberately `string | undefined`, NOT `string | null`: server-side it is
   *  three-state — **omitted** leaves the pool unchanged, `''` clears it (inherit from the folder,
   *  else the default pool), any other value moves the node. A JSON `null` deserializes to
   *  "unchanged" and would silently do nothing, so it is not offered here. */
  setNodeBindings: (
    id: string,
    body: {
      profile_id?: string | null;
      credential_id?: string | null;
      vendor?: string | null;
      model?: string | null;
      pool?: string;
      /** `undefined` leaves the name unchanged; `''` is a 400 (the column is NOT NULL). */
      name?: string;
      /** `undefined` leaves the note unchanged; `''` clears it. Same three-state as `pool`, and
       *  for a sharper reason — nothing refills a note the way a poll refills vendor/model. */
      notes?: string;
      /** `undefined` leaves the labels unchanged; otherwise **replaces the whole list**, which is
       *  the node's OWN labels — never the ones it inherits from its folder. To add one label to
       *  many nodes without knowing what else they carry, use `bulkTagNodes` below; to label a
       *  whole subtree at once, put it on the folder with `setNodeGroupTags`. */
      tags?: string[];
      /** `undefined` leaves them unchanged; otherwise replaces the whole list of labels this node
       *  refuses to inherit from its folder chain. Not length-checked server-side — a stored label
       *  may predate the rules a new one follows. */
      tags_excluded?: string[];
    },
  ): Promise<void> => apiPut('/api/v1/nodes/{node_id}/bindings', { path: { node_id: id }, body }),

  /** Replace only this node's note; `''` clears it (ADR-239). Written where the note is shown, on
   *  the Overview tab. Never `setNodeBindings({ notes })`: that body replaces the profile and the
   *  credential, so a note sent through it alone would unbind both. */
  setNodeNotes: (id: string, notes: string): Promise<void> =>
    apiPut('/api/v1/nodes/{node_id}/notes', { path: { node_id: id }, body: { notes } }),

  /** Add and/or remove labels across many nodes at once (ADR-135).
   *
   *  🚨 **Merges.** `add` adds only the labels it names and `remove` deletes only the labels it
   *  names; every other label on every named node survives. That is the difference from
   *  `setNodeBindings` above, which replaces the whole list because the edit dialog knows it.
   *
   *  ⚠️ Writes each node's OWN labels. A label a node inherits from its folder cannot be taken off
   *  it here — that is either a folder edit or an exclusion on the node. */
  bulkTagNodes: (
    nodeIds: string[],
    add: string[],
    remove: string[] = [],
  ): Promise<{ requested: number; applied: number }> =>
    apiPost('/api/v1/nodes/tags', { body: { node_ids: nodeIds, add, remove } }),

  /** Which pool a node effectively belongs to (own > folder > default) and which poller currently
   *  polls it. Separate from `getNode` because it reads the live coordinator, not the inventory. */
  getNodeAssignment: (id: string): Promise<NodeAssignment> =>
    apiGet('/api/v1/nodes/{node_id}/assignment', { path: { node_id: id } }),

  /** When a node was down, in maintenance or not recorded over `period` (ADR-223). */
  getNodeAvailability: (id: string, period: NodeAvailability['period']): Promise<NodeAvailability> =>
    apiGet('/api/v1/nodes/{node_id}/availability', {
      path: { node_id: id },
      query: { period },
    }),

  /** Investigate (ADR-251): is anything on this node running out? Answered in the request. */
  investigateRunningOut: (id: string): Promise<InvestigateReport> =>
    apiGet('/api/v1/nodes/{node_id}/investigate/running-out', { path: { node_id: id } }),

  /** Investigate over a folder and every folder beneath it (ADR-251 decision 12). */
  investigateFolderRunningOut: (id: string): Promise<FolderInvestigateReport> =>
    apiGet('/api/v1/node-groups/{id}/investigate/running-out', { path: { id } }),

  /** The pools that exist, for the assignment picker. View-gated; names only.
   *  Separate from `listPollers` (which scans the whole node table to build its per-pool counts). */
  listPools: (): Promise<PoolsResponse> => apiGet('/api/v1/pools'),

  /** Describe a pool deliberately (ADR-107). Admin-gated.
   *
   *  ⚠️ Creating one starts nothing: a pool does work only once nodes are assigned to it **and** a
   *  poller reports it. With only nodes, the scheduler falls back to legacy per-job publish onto a
   *  subject nobody subscribes to and the jobs are discarded; with only a poller, nothing is
   *  scheduled. The create dialog says so — do not drop that sentence. */
  createPool: (body: { name: string; description?: string | null }): Promise<void> =>
    apiPost('/api/v1/pools', { body }),

  /** Rename a pool and/or replace its description. Omit a field to leave it alone.
   *
   *  🚨 A rename is refused (409 `pool_claimed_by_poller`) while any poller reports the old name.
   *  Renaming moves node and folder assignments but cannot move a poller — its pool comes from
   *  `YAGRA_POLLER_POOL` at its own site — so the nodes would land in a pool nothing serves. */
  updatePool: (
    name: string,
    body: { name?: string; description?: string | null },
  ): Promise<void> => apiPut('/api/v1/pools/{name}', { path: { name }, body }),

  /** Stop describing a pool. Refused (409 `pool_in_use`) while nodes, folders or pollers name it —
   *  the name is derived from those too, so the delete would appear to work and change nothing. */
  deletePool: (name: string): Promise<void> =>
    apiDelete('/api/v1/pools/{name}', { path: { name } }),

  /** Point a pool's members at one that still has a poller, until its own site is back
   *  (ADR-107 Inc.4). Reversible — `restorePool` puts each member back where this found it.
   *
   *  🚨 Only worth doing when THIS deployment can reach those devices. A site poller usually exists
   *  because it cannot, and covering them from here turns one accurate pool alert into a false
   *  `unreachable` for every node. The UI must make the operator assert that, never default to it. */
  takeOverPool: (name: string, to: string): Promise<PoolTakeoverResult> =>
    apiPost('/api/v1/pools/{name}/takeover', { path: { name }, body: { to } }),

  /** Put a covered pool's members back where they were — each to its own recorded assignment, which
   *  for a node that was inheriting means no assignment at all. */
  restorePool: (name: string): Promise<PoolTakeoverResult> =>
    apiPost('/api/v1/pools/{name}/restore', { path: { name } }),

  /** Move a node to a poll-pool. `''` clears it back to inherited (folder, else default pool).
   *
   *  Single-field on purpose — do NOT reach for `setNodeBindings({ pool })`: that endpoint
   *  overwrites profile/credential/vendor/model unconditionally and would blank all four. */
  setNodePool: (id: string, pool: string): Promise<void> =>
    apiPut('/api/v1/nodes/{node_id}/pool', { path: { node_id: id }, body: { pool } }),

  /** Monitor a device node at another address (ADR-281). Says what became of its config backup. */
  setNodeAddress: (id: string, address: string): Promise<NodeAddressChanged> =>
    apiPut('/api/v1/nodes/{node_id}/address', { path: { node_id: id }, body: { address } }),

  /** Poll MANY nodes now, in one request (ADR-124 Inc.12) — the batch form of `pollNode`.
   *
   *  ⚠️ `dispatched` can be lower than `requested`: an id may name a node deleted since the page
   *  loaded, or one outside this token's scope. `jobs` counts the poll jobs published, which is
   *  several per node. */
  pollNodes: (
    nodeIds: string[],
  ): Promise<{ requested: number; dispatched: number; jobs: number }> =>
    apiPost('/api/v1/nodes/poll', { body: { node_ids: nodeIds } }),

  /** Which of these nodes would take their device's name (ADR-208 Inc.2). **Writes nothing.** */
  previewNameFromDevice: (nodeIds: string[]): Promise<NameFromDevicePreview> =>
    apiPost('/api/v1/nodes/name-from-device/preview', { body: { node_ids: nodeIds } }),

  /** Rename nodes to their device's name, each only while it still holds what the preview showed.
   *  ⚠️ `applied` can be lower than `requested`: show both numbers. */
  applyNameFromDevice: (body: NameFromDeviceBody): Promise<NameFromDeviceResult> =>
    apiPost('/api/v1/nodes/name-from-device', { body }),

  /** Move MANY nodes to one poll-pool (`''` ⇒ back to inherited) in one request (ADR-124 Inc.10).
   *
   *  Re-homing a site onto different pollers rarely follows folder boundaries, so neither
   *  `setNodeGroupPool` (a whole folder) nor `setNodePool` (one node, one request) serves it.
   *
   *  ⚠️ `applied` can be lower than `requested`: an id may name a node deleted since the page
   *  loaded, or one outside this token's scope. Show both numbers. */
  setNodesPool: (
    nodeIds: string[],
    pool: string,
  ): Promise<{ requested: number; applied: number }> =>
    apiPost('/api/v1/nodes/pool', { body: { node_ids: nodeIds, pool } }),

  /** Move a folder to a poll-pool (`''` ⇒ inherit). Every node beneath it without a pool of its
   *  own follows on the next sweep. */
  setNodeGroupPool: (id: string, pool: string): Promise<void> =>
    apiPut('/api/v1/node-groups/{id}/pool', { path: { id }, body: { pool } }),

  // `setNodeGroup` (`PUT /nodes/{node_id}/group`) was here until ADR-124 Inc.4 and is gone: the
  // drop was its last caller, and it now sends `moveNodes` like every other move on the screen.
  // **The endpoint stays** — it is published in the OpenAPI document and an external client may
  // hold it — but nothing in the WebUI reaches it, which is also what takes decision 8's unscoped
  // write out of the operator's hands. Do not add a second client for it.

  /** Move MANY nodes into one folder (or `null` to ungroup them all) in one request.
   *
   *  `placement` names the sibling node to land next to (`before` or `after`, not both); omitted
   *  appends to the end of the folder, which is what the dialogs and the selection bar send.
   *  🚨 **This is the whole of ADR-124 Inc.8** — a drag between two rows used to call the
   *  single-node `placeNode` for one node and silently append for several, so the same gesture
   *  answered differently at one node and at three.
   *
   *  ⚠️ `moved` can be lower than `requested`: an id may name a node deleted since the page
   *  loaded, or one outside this token's scope. Show both numbers rather than the count that was
   *  asked for — that is the whole reason the endpoint returns two. */
  moveNodes: (
    nodeIds: string[],
    groupId: string | null,
    placement?: { before?: string; after?: string },
  ): Promise<{ requested: number; moved: number }> =>
    apiPost('/api/v1/nodes/move', {
      body: { node_ids: nodeIds, group_id: groupId, ...placement },
    }),

  /** Delete MANY nodes in one request (ADR-124 Inc.6).
   *
   *  ⚠️ `deleted` can be lower than `requested`: an id may name a node already gone, or one in a
   *  folder this token cannot see. Show both numbers rather than the count that was asked for. */
  deleteNodes: (nodeIds: string[]): Promise<{ requested: number; deleted: number }> =>
    apiPost('/api/v1/nodes/delete', { body: { node_ids: nodeIds } }),

  /** Which folder's IP range contains each of these nodes' addresses (ADR-124 decision 5/6).
   *
   *  **Writes nothing.** It proposes; the move that may follow is `moveNodes`. The containment
   *  test runs in PostgreSQL because a scoped caller is served breadcrumb folders with their
   *  prefixes cleared, so the same arithmetic done in the browser would quietly miss ranges. */
  previewMoveByPrefix: (nodeIds: string[]): Promise<MovePreview> =>
    apiPost('/api/v1/nodes/move-preview', { body: { node_ids: nodeIds } }),

  /** The same proposal for every node in a folder's subtree, or in the whole inventory when
   *  `groupId` is null — the server collects them, so the tree need not have loaded them (ADR-176). */
  previewMoveBySubtree: (groupId: string | null): Promise<SubtreeMovePreview> =>
    apiPost('/api/v1/nodes/move-preview/subtree', { body: { group_id: groupId } }),

  /** Apply what the IP-range preview proposed: every destination in one request and one
   *  transaction, so a failure moves nothing (ADR-172 decision 2). */
  moveNodesByPrefix: (
    destinations: readonly { groupId: string; nodeIds: string[] }[],
  ): Promise<{ results: { group_id: string; requested: number; moved: number }[] }> =>
    apiPost('/api/v1/nodes/move-by-prefix', {
      body: { moves: destinations.map((d) => ({ group_id: d.groupId, node_ids: d.nodeIds })) },
    }),

  // `placeNode` (`PUT /nodes/{node_id}/placement`) was here until ADR-124 Inc.8 and is gone, for
  // the same reason `setNodeGroup` above went in Inc.4: the drag was its only caller, and a drop
  // beside a sibling now sends `moveNodes` with `before`/`after` whether it carries one node or
  // thirty. **The endpoint stays** — published in the OpenAPI document, and an external client may
  // hold it — but nothing in the WebUI reaches it. Do not add a second client for it.

  /** The node groups (the inventory folder tree; flat list with parent links). */
  listNodeGroups: (): Promise<NodeGroup[]> => apiGet('/api/v1/node-groups'),

  /** The subnets a folder's devices (and its subfolders') carry that its IP prefixes do not cover
   *  (ADR-170). `too_many_nodes` (400) for a folder holding more devices than one report reads. */
  getPrefixGaps: (id: string): Promise<PrefixGapReport> =>
    apiGet('/api/v1/node-groups/{id}/prefix-gaps', { path: { id } }),

  // ── Troubleshoot analysis jobs (ADR-022) ──
  /** Recent analysis jobs (the runs list), newest first. */
  listAnalysisJobs: (limit?: number): Promise<AnalysisJob[]> =>
    apiGet('/api/v1/analysis/jobs', { query: { limit } }),

  /** One analysis job by id. */
  getAnalysisJob: (id: string): Promise<AnalysisJob> =>
    apiGet('/api/v1/analysis/jobs/{id}', { path: { id } }),

  /** A job's findings (the report list), highest score first. */
  getAnalysisFindings: (id: string): Promise<AnalysisFinding[]> =>
    apiGet('/api/v1/analysis/jobs/{id}/findings', { path: { id } }),

  /** Findings across every run (the All-findings screen), newest first. Keyset-paged: pass the last row's
   *  `at`/`id` back as `before`/`before_id`. */
  searchFindings: (query: SavedFindingsQuery): Promise<SavedFinding[]> =>
    apiGet('/api/v1/analysis/findings', { query }),

  /** Launch a background analysis job; the returned row progresses over SSE. */
  createAnalysisJob: (body: AnalysisJobInput): Promise<AnalysisJob> =>
    apiPost('/api/v1/analysis/jobs', { body }),

  /** Cancel a running analysis job. */
  cancelAnalysisJob: (id: string): Promise<{ cancelled: boolean }> =>
    apiPost('/api/v1/analysis/jobs/{id}/cancel', { path: { id } }),

  /** Recurring analyses, soonest first. */
  listAnalysisSchedules: (): Promise<AnalysisSchedule[]> => apiGet('/api/v1/analysis/schedules'),

  /** Create a recurring analysis. */
  createAnalysisSchedule: (body: AnalysisScheduleInput): Promise<{ id: string }> =>
    apiPost('/api/v1/analysis/schedules', { body }),

  /** Replace a recurring analysis; `next_run_at` is recomputed from the new cadence. */
  updateAnalysisSchedule: (id: string, body: AnalysisScheduleInput): Promise<void> =>
    apiPut('/api/v1/analysis/schedules/{id}', { path: { id }, body }),

  /** Delete a recurring analysis. */
  deleteAnalysisSchedule: (id: string): Promise<void> =>
    apiDelete('/api/v1/analysis/schedules/{id}', { path: { id } }),

  // ── Reports (Dashboard → Reports) ──
  /** The report-section catalog (drives the builder). */
  listReportSections: (): Promise<ReportSectionDef[]> => apiGet('/api/v1/reports/sections'),

  /** All report definitions (templates). */
  listReportDefinitions: (): Promise<ReportDefinition[]> => apiGet('/api/v1/reports/definitions'),

  /** Create a report definition (admin only). */
  createReportDefinition: (body: ReportDefinitionInput): Promise<ReportDefinition> =>
    apiPost('/api/v1/reports/definitions', { body }),

  /** Update a report definition (admin only). */
  updateReportDefinition: (id: string, body: ReportDefinitionInput): Promise<{ ok: boolean }> =>
    apiPut('/api/v1/reports/definitions/{id}', { path: { id }, body }),

  /** Delete a report definition (admin only). */
  deleteReportDefinition: (id: string): Promise<void> =>
    apiDelete('/api/v1/reports/definitions/{id}', { path: { id } }),

  /** Generate a report from a definition now (admin only); the run progresses over SSE. */
  runReport: (id: string): Promise<ReportRun> =>
    apiPost('/api/v1/reports/definitions/{id}/run', { path: { id } }),

  /** Saved report runs, newest first. */
  listReportRuns: (limit?: number): Promise<ReportRun[]> =>
    apiGet('/api/v1/reports/runs', { query: { limit } }),

  /** One report run with its rendered result (the viewer). */
  getReportRun: (id: string): Promise<ReportRunDetail> =>
    apiGet('/api/v1/reports/runs/{id}', { path: { id } }),

  /** Delete a saved report run (admin only). */
  deleteReportRun: (id: string): Promise<void> =>
    apiDelete('/api/v1/reports/runs/{id}', { path: { id } }),

  /** Download a report run as html|csv|pdf. Fetches with the bearer token (so it works on an
   *  auth-enabled deployment, unlike a plain anchor href) and returns a Blob to save. */
  exportReportRun: async (id: string, format: 'html' | 'csv' | 'pdf'): Promise<Blob> =>
    (
      await fetchBlob(
        `/api/v1/reports/runs/${encodeURIComponent(id)}/export?format=${format}`,
        'export_failed',
      )
    ).blob,

  /** All report schedules. */
  listReportSchedules: (): Promise<ReportSchedule[]> => apiGet('/api/v1/reports/schedules'),

  /** Create a report schedule (admin only). */
  createReportSchedule: (body: ReportScheduleInput): Promise<{ id: string }> =>
    apiPost('/api/v1/reports/schedules', { body }),

  /** Update a report schedule (admin only). */
  updateReportSchedule: (id: string, body: ReportScheduleInput): Promise<{ ok: boolean }> =>
    apiPut('/api/v1/reports/schedules/{id}', { path: { id }, body }),

  /** Delete a report schedule (admin only). */
  deleteReportSchedule: (id: string): Promise<void> =>
    apiDelete('/api/v1/reports/schedules/{id}', { path: { id } }),

  /** Generate a schedule's report now and send it to the schedule's channels (ADR-279). */
  sendReportSchedule: (id: string): Promise<ReportRun> =>
    apiPost('/api/v1/reports/schedules/{id}/send', { path: { id } }),

  /** Create a node group. `parent_id` nests it under another group; `pool` assigns a poll-pool that
   *  its nodes inherit (omit or `''` ⇒ inherit from an ancestor, else the default pool). */
  createNodeGroup: (body: {
    name: string;
    group_type: GroupType;
    parent_id?: string | null;
    pool?: string;
  }): Promise<{ id: string }> => apiPost('/api/v1/node-groups', { body }),

  /** Rename / re-type / re-parent (move) a node group, and optionally move its poll-pool. `pool`
   *  has the same three-state contract as `setNodeBindings`: omitted = unchanged, `''` = inherit. */
  updateNodeGroup: (
    id: string,
    body: { name: string; group_type: GroupType; parent_id?: string | null; pool?: string },
  ): Promise<void> => apiPut('/api/v1/node-groups/{id}', { path: { id }, body }),

  /** Drag-reorder a group: re-parent it under `parent_id` (`null` ⇒ top level) next to a sibling
   *  row. `before`/`after` name the sibling (at most one; omit both to append). Cycle-guarded.
   *
   *  ⚠️ **The sibling may be a node** (ADR-162): a folder and a node under one parent are one
   *  ordered list, and the server looks the anchor up in the merged list. */
  placeNodeGroup: (
    id: string,
    body: { parent_id: string | null; before?: string; after?: string },
  ): Promise<void> => apiPut('/api/v1/node-groups/{id}/placement', { path: { id }, body }),

  /** Arrange a folder's **direct** children in name order, writing the tree's stored order
   *  (ADR-130, amended by ADR-162). Subfolders and member nodes are renumbered as **one list**, so
   *  A→Z means A→Z over everything in the folder; folders deeper down are untouched.
   *
   *  🚨 **This replaces an order somebody arranged by hand and there is no undo.** The caller is
   *  expected to have named the folder deliberately — it is reached by right-clicking it. */
  sortNodeGroupChildren: (id: string, direction: 'asc' | 'desc'): Promise<void> =>
    apiPost('/api/v1/node-groups/{id}/sort', { path: { id }, body: { direction } }),

  /** Set or clear a folder's map pin — the coordinates the dashboard's Geo map widget places.
   *  Both fields or neither; `null`/`null` clears it. Validated server-side as well. */
  setNodeGroupGeo: (
    id: string,
    body: { latitude: number | null; longitude: number | null },
  ): Promise<void> => apiPut('/api/v1/node-groups/{id}/geo', { path: { id }, body }),

  /** Set or clear the time zone a folder's nodes keep delivery hours in (ADR-226). Refused with
   *  `time_zone_from_netbox` while the folder's NetBox Site names one. */
  setNodeGroupTimeZone: (id: string, time_zone: string | null): Promise<void> =>
    apiPut('/api/v1/node-groups/{id}/time-zone', { path: { id }, body: { time_zone } }),

  /** Replace a folder's **hand-made** IP ranges (ADR-131).
   *
   *  ⚠️ Whole list, not a diff — `{ prefixes: [] }` clears them, which is why there is no
   *  companion delete. Ranges a NetBox sync owns are untouched and cannot be sent here: the server
   *  refuses one with `prefix_owned_by_sync` rather than silently dropping it. */
  setNodeGroupPrefixes: (
    id: string,
    prefixes: { prefix: string; description: string }[],
  ): Promise<void> =>
    apiPut('/api/v1/node-groups/{id}/prefixes', { path: { id }, body: { prefixes } }),

  /** Replace a folder's labels (ADR-135 inc. 2).
   *
   *  🚨 **Every folder and node beneath it carries these**, including ones discovered later — that
   *  is the difference from `bulkTagNodes`, which copies onto the rows that exist right now. A
   *  descendant that does not want one refuses it with its own `tags_excluded`.
   *
   *  Whole value, both lists: `{ tags: [], tags_excluded: [] }` clears them. A sub-resource rather
   *  than a field on `updateNodeGroup` because this write is group-scoped and that one is not. */
  setNodeGroupTags: (id: string, tags: string[], tagsExcluded: string[] = []): Promise<void> =>
    apiPut('/api/v1/node-groups/{id}/tags', {
      path: { id },
      body: { tags, tags_excluded: tagsExcluded },
    }),

  /** Replace a folder's note; `''` clears it (ADR-239). Group-scoped, like `setNodeGroupTags`. */
  setNodeGroupNotes: (id: string, notes: string): Promise<void> =>
    apiPut('/api/v1/node-groups/{id}/notes', { path: { id }, body: { notes } }),

  /** Delete a node group. Its child groups + member nodes re-parent up; nodes are never deleted. */
  deleteNodeGroup: (id: string): Promise<void> =>
    apiDelete('/api/v1/node-groups/{id}', { path: { id } }),

  /** Device-class profiles. */
  listProfiles: (): Promise<ProfileSummary[]> => apiGet('/api/v1/profiles'),

  /** Create a profile (name + optional category/vendor). */
  createProfile: (body: ProfileInput): Promise<{ id: string }> =>
    apiPost('/api/v1/profiles', { body }),

  /** Update a profile's name / category / vendor. */
  updateProfile: (id: string, body: ProfileInput): Promise<void> =>
    apiPut('/api/v1/profiles/{id}', { path: { id }, body }),

  /** Delete a profile. */
  deleteProfile: (id: string): Promise<void> => apiDelete('/api/v1/profiles/{id}', { path: { id } }),

  // Threshold rules (hierarchical overrides; most-specific scope wins). A `//` and not a doc
  // block: it describes the group below rather than any one method, and a doc block here would
  // attach itself to `listThresholds` and displace that method's own.
  /** A capped page of threshold rules, narrowed server-side.
   *
   *  ⚠️ Takes the whole query object rather than naming fields: hand-listing them is how
   *  `listAlertHistory` silently dropped every History filter — TypeScript checks excess
   *  properties on object *literals* only, and a value returned by `queryFor()` is not one. */
  listThresholds: (query?: ThresholdQuery): Promise<ThresholdPage> =>
    apiGet('/api/v1/thresholds', { query }),

  /** Create a threshold rule. */
  createThreshold: (body: ThresholdInput): Promise<{ id: string }> =>
    apiPost('/api/v1/thresholds', { body }),

  /** Overwrite a threshold rule, keeping its id.
   *
   *  The id is kept deliberately: the alert engine keys its state on `(node, metric)`, never on
   *  the rule's id, so an edit cannot strand an open alert — and unlike delete-and-recreate it
   *  leaves no window in which the rule does not exist and the fleet is not paged. */
  updateThreshold: (id: string, body: ThresholdInput): Promise<void> =>
    apiPut('/api/v1/thresholds/{id}', { path: { id }, body }),

  /** Delete a threshold rule. */
  deleteThreshold: (id: string): Promise<void> =>
    apiDelete('/api/v1/thresholds/{id}', { path: { id } }),

  /** A node's collection items. `resolved` returns the effective set (the profile's
   *  templates overridden by node-level items) rather than just the node-level overrides. */
  listNodeCollection: (id: string, resolved = false): Promise<StoredCollectionItem[]> =>
    arm(
      apiGet('/api/v1/nodes/{node_id}/collection', {
        path: { node_id: id },
        query: { resolved: resolved ? true : undefined },
      }),
    ),

  /** Add (or update) a collection item on a node (overrides the profile/template default). */
  addNodeCollection: (id: string, body: CollectionItemInput): Promise<{ id: string }> =>
    apiPost('/api/v1/nodes/{node_id}/collection', { path: { node_id: id }, body }),

  /** Delete a node-scope collection item by id. */
  deleteCollectionItem: (itemId: string): Promise<void> =>
    apiDelete('/api/v1/collection/{item_id}', { path: { item_id: itemId } }),

  /** Reusable collection templates (named metric bundles profiles attach). */
  listCollectionTemplates: (): Promise<CollectionTemplate[]> =>
    apiGet('/api/v1/collection-templates'),

  /** Create a template. 409 `template_name_taken` if the name is in use. */
  createCollectionTemplate: (body: { name: string; description?: string }): Promise<{ id: string }> =>
    apiPost('/api/v1/collection-templates', { body }),

  /** Delete a template (also detaches it from every profile). */
  deleteCollectionTemplate: (id: string): Promise<void> =>
    apiDelete('/api/v1/collection-templates/{id}', { path: { id } }),

  /** The curated OID catalog (MIB repository), optionally filtered by a substring.
   *
   *  The only endpoint still addressed by a hand-built URL: it percent-encodes the search term
   *  (`if%20hc`) where every other filter is form-encoded (`if+hc`). Both decode to the same value
   *  server-side, but the request assertions compare whole URL strings, so routing this through
   *  `buildUrl` would rewrite a URL nobody asked to change. */
  listMibCatalog: (q?: string): Promise<MibCatalogEntry[]> =>
    request(q ? `/api/v1/mib-catalog?q=${encodeURIComponent(q)}` : '/api/v1/mib-catalog'),

  /** Add a catalog entry. 409 `metric_name_taken` if the name is in use. */
  createMibEntry: (body: {
    metric_name: string;
    oid: string;
    collection: CollectionKind;
    metric_kind: MetricKind;
    vendor?: string;
    description?: string;
  }): Promise<{ id: string }> => apiPost('/api/v1/mib-catalog', { body }),

  /** Delete a catalog entry. */
  deleteMibEntry: (id: string): Promise<void> =>
    apiDelete('/api/v1/mib-catalog/{id}', { path: { id } }),

  /** Start a discovery sweep over explicit target IPs (the UI expands a CIDR). Stored
   *  credentials go by id (resolved server-side). The WebUI scans with stored credentials
   *  only; `communities` remains an optional ad-hoc extra for external automation.
   *
   *  `pool` decides **which site the sweep runs from** (ADR-068). Omitted, the job goes to the
   *  global subject where every poller competes for it, so a remote-site poller can end up
   *  sweeping head office — reaching nothing and reporting a successful, empty scan. The server
   *  also falls back to that global route when the named pool has no live poller, which is why the
   *  scan's own `pool` field (the route actually taken) is the one to trust afterwards. */
  startDiscoveryScan: (body: {
    targets: string[];
    communities?: string[];
    credential_ids: string[];
    pool?: string;
    /** Try SNMP on addresses that do not answer ICMP (ADR-068 Inc.3). Omitted means no — the fast
     *  path, and a deliberate change from what every earlier release did. */
    snmp_when_unreachable?: boolean;
  }): Promise<{ scan_id: string }> => apiPost('/api/v1/discovery/scan', { body }),

  /** Poll a discovery scan's status + candidates. */
  getDiscoveryScan: (id: string): Promise<DiscoveryScan> =>
    apiGet('/api/v1/discovery/scan/{id}', { path: { id } }),

  /** The sweeps this core is holding, newest first — what lets the Discovery page reattach to a
   *  scan after the operator navigated away.
   *
   *  ⚠️ In-memory on the server: a restarted core answers `[]` while a poller may still be
   *  sweeping. "Empty" therefore means "this core knows of none", never "none ran". */
  listDiscoveryScans: (limit?: number): Promise<DiscoveryScanSummary[]> =>
    apiGet('/api/v1/discovery/scans', { query: { limit } }),

  /** Ask the poller running a sweep to stop (ADR-068 Increment 2).
   *
   *  ⚠️ **A 200 means the stop was published, not that the sweep stopped.** Core broadcasts it and
   *  cannot know who acted; the scan's own `state` going to `cancelled` is the confirmation, and a
   *  sweep that reaches `done` instead finished before the stop landed. `poller_supports_cancel`
   *  is an advance warning, not a verdict — see the field's own note. */
  cancelDiscoveryScan: (id: string): Promise<CancelRequested> =>
    apiPost('/api/v1/discovery/scan/{id}/cancel', { path: { id } }),

  /** Recent discovered (unclassified) devices across scans — the dashboard discovery queue. */
  getDiscoveryCandidates: (limit?: number): Promise<DiscoveryCandidate[]> =>
    apiGet('/api/v1/discovery/candidates', { query: { limit } }),

  /** Poll-loop self-monitoring (last sweep / jobs per round / results total). */
  getPollerHealth: (): Promise<PollerHealth> => apiGet('/api/v1/poller-health'),

  /** The registered distributed-poller fleet + per-pool summary (ADR-009/020). View-gated;
   *  returns the standard 503 (`admin_unavailable`) in skeleton mode. */
  listPollers: (): Promise<PollersResponse> => apiGet('/api/v1/pollers'),

  /** The nodes a poller currently holds in its published working set — the Pollers-page drill-down
   *  ("if this poller dies, what stops being monitored?"). Capped server-side; the response says
   *  whether it was truncated. */
  listPollerNodes: (id: string, limit?: number): Promise<PollerNodesResponse> =>
    apiGet('/api/v1/pollers/{id}/nodes', { path: { id }, query: { limit } }),

  /** Remove a decommissioned poller from the durable inventory. Rejects with a typed `ApiError`:
   *  409 `poller_online` if it is currently online (stop it first), 404 `poller_not_found` if it is
   *  unknown. ManageConfig-gated. */
  deletePoller: (id: string): Promise<void> => apiDelete('/api/v1/pollers/{id}', { path: { id } }),

  /** Recent core↔poller visibility outages (Phase 3 store-and-forward). View-gated; degrades to an
   *  empty list on a DB read error, and returns 503 (`admin_unavailable`) in skeleton mode. */
  listMonitoringGaps: (): Promise<MonitoringGap[]> => apiGet('/api/v1/monitoring-gaps'),

  /** Yagra self-health: reachability of PostgreSQL / TSDB / bus (indirect). */
  getSystemHealth: (): Promise<SystemHealth> => apiGet('/api/v1/system-health'),

  /** Current host resources (CPU/load/mem/disk) for core + every poller reporting telemetry.
   *  Powers the System Health "Host resources" instance selector + the Pollers table columns. */
  getSystemHosts: (): Promise<SystemHostsResponse> => apiGet('/api/v1/system/hosts'),

  /** Host CPU/load/mem/disk/network trends for one instance (`core` or a poller id) over a window.
   *  The `network` points are bytes moved per step of `step_secs`, not rates (ADR-137). */
  getHostMetricRange: (
    instance: string,
    opts?: { from?: number; to?: number; step?: number },
  ): Promise<HostMetricRange> =>
    apiGet('/api/v1/system/hosts/{instance}/metrics/range', {
      path: { instance },
      query: { from: opts?.from, to: opts?.to, step: opts?.step },
    }),

  /** Running core/API version (for Settings ▸ About). Public — no auth required. */
  getVersion: (): Promise<VersionInfo> => apiGet('/api/v1/version'),

  /** Which binary is actually running, how much schema is applied, and whether this deployment
   *  could still be taken back to an earlier release (Settings ▸ Upgrade, ADR-050).
   *  Needs manage-configuration. */
  getUpgradeStatus: (): Promise<UpgradeStatus> => apiGet('/api/v1/system/upgrade'),

  /** Move this deployment to a release. Returns as soon as the updater has the request — the work
   *  outlives core, which restarts partway through, so poll `getUpgradeStatus` for the outcome. */
  /** Move this deployment, and the pollers named, to `targetTag` (ADR-050, ADR-051 Inc.6).
   *
   *  `includeCore` false moves only the pollers, and then `targetTag` must be the version this core
   *  already runs — a poller may not be sent to a release core has not reached (ADR-009).
   *
   *  ⚠️ `pollers` is sent even when it names everything. Omitting it means "every poller that can
   *  move", which is what the route meant before the field existed; `[]` means none. Letting the
   *  caller decide between those two by passing `undefined` would make unticking every row upgrade
   *  the whole fleet. */
  applyUpgrade: (
    targetTag: string,
    includeCore: boolean,
    pollers: string[],
  ): Promise<UpgradeRunAccepted> =>
    apiPost('/api/v1/system/upgrade', {
      body: { target_tag: targetTag, include_core: includeCore, pollers },
    }),

  /** Ask the updater to re-read the registry now rather than on its own 24-hour clock (ADR-050).
   *  Accepted asynchronously — the answer arrives as a newer `available.written_at` on the next
   *  `getUpgradeStatus`, so callers watch that rather than this promise. */
  checkUpgrades: (): Promise<void> => apiPost('/api/v1/system/upgrade/check', {}),

  /** Bring every self-upgrading poller onto this core's build (ADR-051 Inc.4).
   *
   *  Nothing in this deployment restarts — the work happens at the sites, one poller at a time per
   *  pool. Accepted asynchronously and answered by `poller_alignment.pollers` shrinking on later
   *  `getUpgradeStatus` calls; a convergence takes minutes, so nothing waits on this promise. */
  alignPollers: (): Promise<AlignPollersAccepted> =>
    apiPost('/api/v1/system/upgrade/pollers', {}),

  /** Turn upgrading from the WebUI on or off for this deployment (ADR-050). Stored in the
   *  database, so it survives the upgrades it governs; the updater picks it up within one beat. */
  setUpgradeEnabled: (enabled: boolean): Promise<void> =>
    apiPut('/api/v1/system/upgrade/enabled', { body: { enabled } }),

  // ── Moving this whole deployment to another server (ADR-121) ─────────────────────────────────
  //
  // 🚨 `downloadRelocationArchive` returns the KEK and every stored credential in one file. It is
  // the only call in this client that does, which is why it is a POST: `audit_mw` records mutating
  // requests, and a GET would have left no audit row for the one download that most needs one.

  /** What the relocation mechanism can do and what it is doing (Settings ▸ Move to another
   *  server). Admin-only, plus ManageSystem. */
  getRelocation: (): Promise<RelocationStatus> => apiGet('/api/v1/system/relocation'),

  /** The tail of the current run's log, including the restore running on the *other* host. */
  getRelocationLog: (tail = 200): Promise<RelocationLog> =>
    apiGet('/api/v1/system/relocation/log', { query: { tail } }),

  /** Build an archive, and — depending on `mode` — send it to another server and restore it there.
   *
   *  Returns as soon as the updater has the request; the work takes minutes and outlives this
   *  call, so poll `getRelocation` for the outcome.
   *
   *  ⚠️ `req.auth` carries a password or a private key. It is sent once and never stored: core
   *  writes it to a 0600 file the sidecar reads and deletes. Do not put it in the store, the URL
   *  or `localStorage`. */
  startRelocation: (req: RelocationRequest): Promise<RelocationAccepted> =>
    apiPost('/api/v1/system/relocation', { body: req }),

  /** Download the archive. See the warning above — treat the file exactly as the KEK itself. */
  downloadRelocationArchive: (): Promise<Download> =>
    fetchBlob('/api/v1/system/relocation/archive', 'relocation_download_failed', {
      method: 'POST',
    }),

  /** Delete the archive and any staged SSH credentials. */
  deleteRelocation: (): Promise<void> => apiDelete('/api/v1/system/relocation'),

  /** Install a release from a `docker save` archive, for a site with no reachable registry
   *  (ADR-050 Increment 3). The path is written out because the body is raw bytes, not JSON, so
   *  the generated helpers do not cover it — the same reason the two downloads write theirs out. */
  uploadUpgradeBundle: (
    file: Blob,
    targetTag: string,
    onProgress?: (fraction: number) => void,
  ): Promise<UpgradeRunAccepted> =>
    uploadRaw(
      `/api/v1/system/upgrade/bundle?target_tag=${encodeURIComponent(targetTag)}`,
      file,
      onProgress,
    ),

  /** Import selected discovered devices as nodes.
   *
   *  `group_id` files every node in the batch under one folder (ADR-100 decision 10) — the site
   *  the sweep was aimed at. Omitted, they land at the tree root, which is what every import did
   *  before folders could be swept.
   *
   *  `fileByPrefix` (ADR-131) makes the server file each device into the folder whose IP range
   *  contains its address instead, and `group_id` becomes the **fallback** for one no range covers
   *  — or that two folders claim equally well. Still one folder per request either way: there is
   *  deliberately no per-row destination. */
  importDiscovered: (
    nodes: {
      address: string;
      name: string;
      profile_id?: string;
      credential_id?: string;
      vendor?: string;
      model?: string;
      sys_descr?: string;
    }[],
    groupId?: string,
    fileByPrefix?: boolean,
    /** Switch config backup on for the nodes created (ADR-224 Inc.3). */
    configBackup?: {
      input: BackupInput;
      login_order: string[] | null;
      login_protocols: LoginProtocol[];
      auto_save?: boolean;
    },
  ): Promise<ImportResult> =>
    apiPost('/api/v1/discovery/import', {
      body: {
        nodes,
        ...(groupId ? { group_id: groupId } : {}),
        ...(fileByPrefix ? { file_by_prefix: true } : {}),
        ...(configBackup ? { config_backup: configBackup } : {}),
      },
    }),

  /** Which folder's IP range would claim each candidate address (ADR-131).
   *
   *  A proposal, not an action — nothing is written. The match itself has to happen on the server:
   *  a scoped caller is served breadcrumb folders with their prefixes cleared, so the same test
   *  done here would silently miss ranges (`api/groups.rs::visible_groups`). */
  previewDiscoveryImport: (addresses: string[]): Promise<ImportPreview> =>
    apiPost('/api/v1/discovery/import-preview', { body: { addresses } }),

  /** Device-classification rules (discovery → suggested profile), ascending by priority. */
  listClassificationRules: (): Promise<ClassificationRule[]> =>
    apiGet('/api/v1/classification-rules'),

  /** Create a classification rule. 400s on bad regex/prefix/profile. */
  createClassificationRule: (body: ClassificationRuleInput): Promise<{ id: string }> =>
    apiPost('/api/v1/classification-rules', { body }),

  /** Update a classification rule in place. */
  updateClassificationRule: (id: string, body: ClassificationRuleInput): Promise<void> =>
    apiPut('/api/v1/classification-rules/{id}', { path: { id }, body }),

  /** Delete a classification rule. */
  deleteClassificationRule: (id: string): Promise<void> =>
    apiDelete('/api/v1/classification-rules/{id}', { path: { id } }),

  /** Nodes ▸ Reclassify (ADR-140): the device nodes whose profile differs from the one the current
   *  classification rules choose. Computed on the server on every read; nothing is stored. */
  getReclassify: (): Promise<ReclassifyView> => apiGet('/api/v1/reclassify'),

  /** Nodes ▸ Duplicates (ADR-148): device nodes that look like one device registered more than once,
   *  grouped with the evidence for each group. Computed on the server on every read; the cleanup is
   *  `deleteNodes`. */
  getDuplicateNodes: (): Promise<DuplicateNodesView> => apiGet('/api/v1/nodes/duplicates'),

  /** Nodes ▸ Missing IP prefixes (ADR-170 Inc.2): for every site, the subnets its devices carry
   *  that its IP prefixes do not cover. Computed on the server on every read. */
  getSitePrefixGaps: (): Promise<PrefixGapSitesView> => apiGet('/api/v1/prefix-gaps'),
  /** Mark one site's missing subnet as intentional (ADR-170 Inc.4). `siteId` is `null` for the root. */
  ackPrefixGap: (siteId: string | null, subnet: string, note: string): Promise<void> =>
    apiPut('/api/v1/prefix-gaps/acks', { body: { site_id: siteId, subnet, note } }),
  unackPrefixGap: (siteId: string | null, subnet: string): Promise<void> =>
    apiDelete('/api/v1/prefix-gaps/acks', {
      query: siteId ? { site_id: siteId, subnet } : { subnet },
    }),

  /** Nodes ▸ Subnet overlaps (ADR-187): address ranges more than one site carries. Computed on the
   *  server on every read; only the rules and the acknowledgements are stored. */
  getSubnetOverlaps: (): Promise<SubnetOverlapsView> => apiGet('/api/v1/subnet-overlaps'),
  createOverlapRule: (body: OverlapRuleBody): Promise<{ id: string }> =>
    apiPost('/api/v1/subnet-overlaps/rules', { body }),
  updateOverlapRule: (id: string, body: OverlapRuleBody): Promise<void> =>
    apiPut('/api/v1/subnet-overlaps/rules/{id}', { path: { id }, body }),
  deleteOverlapRule: (id: string): Promise<void> =>
    apiDelete('/api/v1/subnet-overlaps/rules/{id}', { path: { id } }),
  /** Record an overlap as deliberate for the sites it spans now. */
  ackOverlap: (key: string, note: string): Promise<void> =>
    apiPut('/api/v1/subnet-overlaps/acks', { body: { key, note } }),
  unackOverlap: (key: string): Promise<void> =>
    apiDelete('/api/v1/subnet-overlaps/acks', { query: { key } }),

  /** Move nodes to the profile the rules choose. Each item echoes the profile the screen showed, so
   *  the server skips — and counts — a node someone re-profiled or locked since. */
  applyReclassify: (
    items: { node_id: string; from_profile_id: string | null; to_profile_id: string }[],
  ): Promise<ReclassifyApplied> => apiPost('/api/v1/reclassify/apply', { body: { items } }),

  /** Fix (or release) the profile of the given nodes against reclassification. */
  lockReclassify: (nodeIds: string[], locked: boolean): Promise<ReclassifyLocked> =>
    apiPost('/api/v1/reclassify/lock', { body: { node_ids: nodeIds, locked } }),

  /** Nodes ▸ Rediscover (ADR-186): re-read one node with its own credential, on its own pool.
   *  With `address`, read the device there instead: the identity check before a node moves to
   *  another of its addresses (ADR-281). */
  startRediscovery: (nodeId: string, address?: string): Promise<StartedRediscovery> =>
    apiPost('/api/v1/nodes/{node_id}/rediscover', {
      path: { node_id: nodeId },
      query: address === undefined ? undefined : { address },
    }),

  /** Where a rediscovery is, and the comparison once the device answered. */
  getRediscovery: (nodeId: string, scanId: string): Promise<RediscoverView> =>
    apiGet('/api/v1/nodes/{node_id}/rediscover/{scan_id}', {
      path: { node_id: nodeId, scan_id: scanId },
    }),

  /** Write what the person accepted. Each field echoes what the dialog showed as current, so the
   *  server refuses (409) rather than overwrite a node someone edited since. */
  applyRediscovery: (
    nodeId: string,
    body: RediscoverApplyBody,
  ): Promise<RediscoverApplied> =>
    apiPost('/api/v1/nodes/{node_id}/rediscover/apply', { path: { node_id: nodeId }, body }),

  /** The metrics in a template. */
  listTemplateItems: (id: string): Promise<StoredCollectionItem[]> =>
    apiGet('/api/v1/collection-templates/{id}/items', { path: { id } }),

  /** Add (or update) a metric in a template. */
  addTemplateItem: (id: string, body: CollectionItemInput): Promise<{ id: string }> =>
    apiPost('/api/v1/collection-templates/{id}/items', { path: { id }, body }),

  /** Delete a metric from a template. */
  deleteTemplateItem: (templateId: string, itemId: string): Promise<void> =>
    apiDelete('/api/v1/collection-templates/{id}/items/{item_id}', {
      path: { id: templateId, item_id: itemId },
    }),

  /** The templates a profile attaches. */
  listProfileTemplates: (id: string): Promise<CollectionTemplate[]> =>
    apiGet('/api/v1/profiles/{id}/templates', { path: { id } }),

  /** Replace the set of templates a profile attaches. */
  setProfileTemplates: (id: string, templateIds: string[]): Promise<void> =>
    apiPut('/api/v1/profiles/{id}/templates', {
      path: { id },
      body: { template_ids: templateIds },
    }),

  /** Credential metadata listing (never includes secret values). */
  listCredentials: (): Promise<CredentialSummary[]> => apiGet('/api/v1/credentials'),

  /** Store a new encrypted credential. */
  createCredential: (body: {
    name: string;
    kind: string;
    secret: string;
    server_auth?: boolean;
  }): Promise<{ id: string }> =>
    apiPost('/api/v1/credentials', { body }),

  /** Update a credential. `name` is required; pass `secret` (with its `kind`) only to replace the
   *  stored secret — omit it to rename in place (the secret is never returned, so editing keeps
   *  the existing one unless you re-enter it). */
  updateCredential: (
    id: string,
    body: { name: string; kind?: string; secret?: string; server_auth?: boolean },
  ): Promise<void> => apiPut('/api/v1/credentials/{id}', { path: { id }, body }),
  /** Replace the try order (ADR-205 Inc.2). `ids` names every stored credential, first to last;
   *  a 409 means one was added or deleted since the list was read. */
  setCredentialOrder: (ids: string[]): Promise<void> =>
    apiPut('/api/v1/credentials/order', { body: { ids } }),

  /** Read a device credential's secret back in plaintext (ADR-210). Every call leaves an audit row;
   *  an integration key answers `400 not_revealable`, an API token `403 token_not_permitted`. */
  revealCredential: (id: string): Promise<RevealedCredential> =>
    apiPost('/api/v1/credentials/{id}/reveal', { path: { id } }),

  /** Delete a credential. Node bindings are cleared with it; a Meraki organization or a NetBox
   *  server that uses it refuses the delete instead (`409 credential_in_use`), which is why the
   *  Credentials page does not offer one for such a row. */
  deleteCredential: (id: string): Promise<void> =>
    apiDelete('/api/v1/credentials/{id}', { path: { id } }),

  /** Active alerts. */
  listAlerts: (): Promise<Alert[]> => apiGet('/api/v1/alerts'),

  /** Alert history page, newest first.
   *
   *  The keyset cursor is a **pair**: pass the last row's `recorded_at` as `before` *and* its `id`
   *  as `before_id`. Both, always — a whole flush of alerts is written in one transaction and
   *  therefore shares one `recorded_at`, so a timestamp-only cursor lands inside that group and
   *  skips its remaining rows. Build it with `pages/historyCursor.ts::nextCursor`. */
  //
  //  ⚠️ Takes the **generated** query type and forwards it whole. The hand-written parameter list
  //  this replaces named only limit/before/before_id, so every filter a caller passed was dropped
  //  here — silently, because `queryFor()` returns a value rather than an object literal and
  //  TypeScript's excess-property check does not apply to those. Do not re-list the fields.
  listAlertHistory: (query?: AlertHistoryQuery): Promise<AlertHistoryRow[]> =>
    apiGet('/api/v1/alerts/history', { query }),

  /** Nodes generating the most alert fires over a trailing window (chronic offenders). */
  getAlertTopNodes: (opts?: { window?: number; limit?: number }): Promise<RankedAlertNodes> =>
    apiGet('/api/v1/alerts/top-nodes', { query: { window: opts?.window, limit: opts?.limit } }),

  /** Alert fires bucketed weekday×hour over the last `days` (heatmap). */
  getAlertCalendar: (days?: number): Promise<CalendarBucket[]> =>
    apiGet('/api/v1/alerts/calendar', { query: { days } }),

  /** Recent up/down transitions (latest fires + recoveries). */
  getAlertTransitions: (limit?: number): Promise<AlertTransition[]> =>
    apiGet('/api/v1/alerts/transitions', { query: { limit } }),

  /** One folder level of the network map (ADR-191): the folder's own linked nodes, its subfolders
   *  as boxes, bundled links, and stubs for links leaving it. `null` is the whole network. Not
   *  paged: the server bounds a level and answers `overflow` past the bound. */
  getTopologyMap: async (group: string | null): Promise<MapLevel> =>
    apiGet('/api/v1/topology/map', { query: { group: group ?? undefined } }),

  /** Operator decisions that override the derived graph (pin / hide).
   *  Not paged — the number of decisions is bounded by what an operator typed in, not by the fleet. */
  getLinkOverrides: async (): Promise<LinkOverrideRow[]> =>
    (await apiGet('/api/v1/topology/link-overrides')).overrides,

  /** Record a decision about a link, replacing any previous decision of the same kind for the pair.
   *  Takes effect on the next derivation cycle. */
  createLinkOverride: (body: {
    a_node: string;
    b_node: string;
    action: LinkOverrideAction;
    note?: string | null;
  }): Promise<{ id: string }> => apiPost('/api/v1/topology/link-overrides', { body }),

  /** Remove a decision, letting the derivation's own answer stand again. */
  deleteLinkOverride: (id: string): Promise<void> =>
    apiDelete('/api/v1/topology/link-overrides/{id}', { path: { id } }),

  /** Replace where the boxes of one map level are placed by hand (ADR-274). The whole level's
   *  placement each time; an empty list returns it to the computed layout. */
  putTopologyPlacement: (
    group: string | null,
    boxes: { box_id: string; x: number; y: number }[],
  ): Promise<void> =>
    apiPut('/api/v1/topology/map/placement', { query: { group: group ?? undefined }, body: { boxes } }),

  /** Move a poller to another pool (ADR-107 Inc.2). Takes effect immediately; nothing restarts.
   *
   *  `on_source_empty` is required **only** when the move would leave the poller's current pool
   *  with monitored inventory and no live poller — the server refuses with `409` otherwise, on
   *  purpose, so a caller that skipped the confirmation gets the refusal rather than an entire pool
   *  that silently stops being polled. `move_nodes` brings that pool's nodes and folders along in
   *  the same transaction; `leave` accepts that they go dark. */
  setPollerPool: (
    id: string,
    body: { pool: string; on_source_empty?: 'move_nodes' | 'leave' },
  ): Promise<void> => apiPut('/api/v1/pollers/{id}/pool', { path: { id }, body }),

  /** Fleet-wide status summary (total + per-state counts), computed server-side so the dashboard
   *  status widgets are correct over the whole fleet, not the first page of nodes. */
  getFleetSummary: (): Promise<FleetSummary> => apiGet('/api/v1/fleet/summary'),

  /** Per-group health rollup (each group's direct-member state counts), computed server-side so the
   *  site-matrix / region-rollup / geo-map widgets aggregate the whole fleet, not the first page of
   *  nodes (A-1). The client joins these to the group tree for names/geo and sums descendants. */
  getFleetGroupSummary: (): Promise<FleetGroupSummary> => apiGet('/api/v1/fleet/group-summary'),

  /** Fleet data coverage + the stale-data watchlist (silent/blind-spot nodes). */
  getFleetCoverage: (): Promise<FleetCoverage> => apiGet('/api/v1/fleet/coverage'),

  /** How many of the caller's nodes are not being watched right now, by reason (ADR-227). */
  getFleetWatch: (): Promise<FleetWatch> => apiGet('/api/v1/fleet/watch'),

  /** Node-state counts over time (fleet health timeline; default last 24h). */
  getStateHistory: (opts?: { from?: number; to?: number }): Promise<StateHistory> =>
    apiGet('/api/v1/fleet/state-history', { query: { from: opts?.from, to: opts?.to } }),

  /** Fleet aggregate ingress/egress (bits/sec) over time (default last 24h). */
  getThroughputRange: (opts?: {
    from?: number;
    to?: number;
    step?: number;
  }): Promise<ThroughputRange> =>
    apiGet('/api/v1/metrics/throughput-range', {
      query: { from: opts?.from, to: opts?.to, step: opts?.step },
    }),

  /** Busiest-links × time throughput heatmap (default top 8 over last 6h). */
  getInterfaceHeatmap: (opts?: {
    limit?: number;
    from?: number;
    to?: number;
    step?: number;
  }): Promise<InterfaceHeatmap> =>
    apiGet('/api/v1/metrics/interface-heatmap', {
      query: { limit: opts?.limit, from: opts?.from, to: opts?.to, step: opts?.step },
    }),

  /** Notification channels (metadata only; the secret config is never returned). */
  listNotificationChannels: (): Promise<NotificationChannel[]> =>
    apiGet('/api/v1/notification-channels'),

  /** Create a notification channel (name + secret config, sealed server-side). */
  createNotificationChannel: (body: {
    name: string;
    config: ChannelConfigInput;
  }): Promise<{ id: string }> => apiPost('/api/v1/notification-channels', { body }),

  /** Enable/disable a channel. */
  setNotificationChannelEnabled: (id: string, enabled: boolean): Promise<void> =>
    apiPut('/api/v1/notification-channels/{id}', { path: { id }, body: { enabled } }),

  /** Delete a channel (and drop it from any rule). */
  deleteNotificationChannel: (id: string): Promise<void> =>
    apiDelete('/api/v1/notification-channels/{id}', { path: { id } }),

  /** Replace a channel's notification template (ADR-039). Both fields go together; `null` on one
   *  restores Yagra's built-in wording for it. A template that does not compile is rejected with
   *  a typed 400 rather than being stored and failing during an outage. */
  setNotificationTemplate: (
    id: string,
    body: { subject: string | null; body: string | null; free_layout?: boolean },
  ): Promise<void> =>
    apiPut('/api/v1/notification-channels/{id}/template', { path: { id }, body }),

  /** Send one test notification through a channel now (ADR-192): the sample alert, through the
   *  channel's template, marked [TEST]. PagerDuty and JSM close the incident it opened. Whether the
   *  channel accepted it comes back in the body, beside a 200. */
  testNotificationChannel: (id: string): Promise<ChannelTestResult> =>
    apiPost('/api/v1/notification-channels/{id}/test', { path: { id } }),

  /** One page of the notification delivery log, newest first (ADR-195). */
  listNotificationDeliveries: (query?: DeliveryQuery): Promise<DeliveryRow[]> =>
    apiGet('/api/v1/notification-deliveries', { query }),

  /** Render a template against a representative alert without saving it. A template that cannot
   *  be used comes back as `problems` alongside the built-in text that would be sent instead —
   *  HTTP 200, because these are notes about the text being typed, not a failed request. */
  previewNotificationTemplate: (body: {
    kind: ChannelKind;
    event?: NotifyEvent;
    /** Which sample alert: a port over its threshold (the default) or a node that stopped
     *  answering, which lacks every breach variable (ADR-039 Inc.2). */
    sample?: PreviewSample;
    subject: string | null;
    body: string | null;
    /** As on the saved template (ADR-199). */
    free_layout?: boolean;
  }): Promise<TemplatePreview> =>
    apiPost('/api/v1/notification-channels/preview', { body }),

  /** Yagra's built-in subject for a node alert, written as a template, per point in the alert's
   *  life. The template editor opens a channel with no template on it (ADR-039 Inc.2). JSM and
   *  email name the node in theirs, so the draft depends on the channel kind (ADR-194). */
  getBuiltinTemplate: (kind: ChannelKind): Promise<BuiltinSubjectTemplate[]> =>
    apiGet('/api/v1/notification-channels/builtin-template', { query: { kind } }),

  /** Every variable a notification template may reference, with what each one means. */
  listTemplateVariables: (): Promise<TemplateVariable[]> =>
    apiGet('/api/v1/notification-channels/template-variables'),

  /** Routing rules (which alerts, by severity, fan out to which channels). */
  listRoutingRules: (): Promise<RoutingRule[]> => apiGet('/api/v1/routing-rules'),

  /** The default route set by the core's environment: whether it exists and which kinds of
   *  channel it sends every alert to — never where (ADR-200 Inc.28). */
  getNotificationDefaultRoute: (): Promise<NotificationDefaultRoute> =>
    apiGet('/api/v1/notification-default-route'),

  /** Create a routing rule. `severity` null ⇒ matches all severities; empty `tags` and
   *  `group_ids` ⇒ every node (ADR-259, ADR-262). */
  createRoutingRule: (body: RoutingRuleBody): Promise<{ id: string }> =>
    apiPost('/api/v1/routing-rules', { body }),

  /** The tags nodes carry, with how many carry each — what a routing rule's tags are picked from
   *  (ADR-259 Inc.2). Given a target, adds how many nodes carry one of its tags or sit inside one
   *  of its folders (ADR-262). Tags are newline-joined, because a tag cannot hold a control
   *  character and may hold a comma; folder ids are comma-joined. */
  listNodeTags: (reach?: {
    tags: readonly string[];
    groups: readonly string[];
    join?: Join;
    /** How the tags combine among themselves (ADR-267). Omitted = any. */
    tagMatch?: TagMatch;
    /** Ask about every node (an empty `reach`), for the zones a rule naming none reads time in. */
    everyNode?: boolean;
  }): Promise<NodeTags> =>
    apiGet('/api/v1/node-tags', {
      query: reach?.everyNode
        ? { reach: '' }
        : reach && (reach.tags.length > 0 || reach.groups.length > 0)
          ? {
              ...(reach.tags.length > 0 ? { reach: reach.tags.join('\n') } : {}),
              ...(reach.groups.length > 0 ? { reach_groups: reach.groups.join(',') } : {}),
              ...(reach.join === 'and' ? { reach_join: 'and' as const } : {}),
              ...(reach.tagMatch === 'all' ? { reach_tag_match: 'all' as const } : {}),
            }
          : undefined,
    }),

  /** Register a tag by name, so the tag fields offer it before anything carries it (ADR-263
   *  Inc.2). Registering one twice is not an error. */
  registerNodeTag: (tag: string): Promise<void> =>
    apiPost('/api/v1/node-tags', { body: { tag } }),

  /** The registered tags, by name: what the tag fields suggest (ADR-263 Inc.2). */
  listRegisteredTags: (): Promise<RegisteredTags> => apiGet('/api/v1/registered-tags'),

  /** Rename a tag on every node, folder, refusal, routing rule and grouping exception at once;
   *  onto an existing tag, the two merge (ADR-263). */
  renameNodeTag: (from: string, to: string): Promise<TagRewritten> =>
    apiPost('/api/v1/node-tags/rename', { body: { from, to } }),

  /** Remove a tag everywhere. `409 tag_still_targeted` while a routing rule or a grouping
   *  exception names this tag and nothing else (ADR-263). */
  deleteNodeTag: (tag: string): Promise<TagRewritten> =>
    apiPost('/api/v1/node-tags/delete', { body: { tag } }),

  /** Enable/disable a rule. */
  setRoutingRuleEnabled: (id: string, enabled: boolean): Promise<void> =>
    apiPut('/api/v1/routing-rules/{id}', { path: { id }, body: { enabled } }),

  /** Replace a rule's name, severity filter, tags and channels; its on/off switch is left alone
   *  (ADR-193, ADR-259). */
  updateRoutingRule: (id: string, body: RoutingRuleBody): Promise<void> =>
    apiPut('/api/v1/routing-rules/{id}/definition', { path: { id }, body }),

  /** Replace the order of the routing rules; every rule's id once, first to last. The first open
   *  rule that matches an alert decides where it goes (ADR-262). A list that names a different
   *  set answers `409 rule_order_stale`. */
  setRoutingRuleOrder: (ids: string[]): Promise<void> =>
    apiPut('/api/v1/routing-rules/order', { body: { ids } }),

  /** Delete a routing rule. */
  deleteRoutingRule: (id: string): Promise<void> =>
    apiDelete('/api/v1/routing-rules/{id}', { path: { id } }),

  /** Delivery-hours schedules and the default time zone (ADR-226). */
  getDeliveryHours: (): Promise<DeliveryHoursConfig> => apiGet('/api/v1/delivery-hours'),

  /** The channels an alert goes to when no routing rule that matches it is open (ADR-262). */
  getRoutingCatchAll: (): Promise<RoutingCatchAll> => apiGet('/api/v1/routing-catch-all'),

  /** Every node grouped by the rules that reach it at `severity`, and where their alerts go across
   *  the week (ADR-262). Reads every node, so it is asked for when the section is open. */
  getRoutingCoverage: (severity: Severity): Promise<RoutingCoverage> =>
    apiGet('/api/v1/routing-coverage', { query: { severity } }),

  /** Where the alerts of the nodes a draft rule reaches would go across the week, judged every
   *  minute, with the rule that decides each stretch (ADR-266). Nothing is saved. */
  previewRoutingRule: (query: PreviewQuery): Promise<RulePreview> =>
    apiGet('/api/v1/routing-rules/preview', { query }),

  /** Replace the catch-all's channels. */
  setRoutingCatchAll: (channel_ids: string[]): Promise<void> =>
    apiPut('/api/v1/routing-catch-all', { body: { channel_ids } }),

  /** Delete a schedule of an earlier version; it holds nothing since ADR-262. */
  deleteDeliveryHours: (id: string): Promise<void> =>
    apiDelete('/api/v1/delivery-hours/{id}', { path: { id } }),

  /** Set the zone a node with no zoned folder above it keeps time in. `null` ⇒ UTC. */
  setDefaultTimeZone: (time_zone: string | null): Promise<void> =>
    apiPut('/api/v1/delivery-hours/default-time-zone', { body: { time_zone } }),

  /** How strongly an outage's alerts are grouped, each folder's own level, and what each level
   *  would do to the outage open now (ADR-236). */
  getAlertGrouping: (): Promise<AlertGroupingConfig> => apiGet('/api/v1/alert-grouping'),

  /** Set the deployment's grouping level. */
  setAlertGroupingLevel: (level: GroupingLevel): Promise<void> =>
    apiPut('/api/v1/alert-grouping/level', { body: { level } }),

  /** Whether a border's notification waits for a failing neighbour to commit (ADR-236 Inc.2). */
  setAlertGroupingWait: (wait: boolean): Promise<void> =>
    apiPut('/api/v1/alert-grouping/wait', { body: { wait } }),

  /** Add an exception to the grouping level: the nodes inside its folders or carrying its tags
   *  group at its level; the weakest exception reaching a node wins (ADR-262). */
  createGroupingException: (body: GroupingExceptionBody): Promise<{ id: string }> =>
    apiPost('/api/v1/alert-grouping/exceptions', { body }),

  /** Replace what an exception applies to and its level. */
  updateGroupingException: (id: string, body: GroupingExceptionBody): Promise<void> =>
    apiPut('/api/v1/alert-grouping/exceptions/{id}', { path: { id }, body }),

  /** Remove an exception; the nodes it reached follow the deployment's level or another one. */
  deleteGroupingException: (id: string): Promise<void> =>
    apiDelete('/api/v1/alert-grouping/exceptions/{id}', { path: { id } }),

  /** Notifications held until their node's delivery hours open (ADR-226). */
  listHeldNotifications: (): Promise<HeldNotification[]> =>
    apiGet('/api/v1/held-notifications'),

  // ── Passive events (syslog / SNMP traps / webhooks) ──

  /** Webhook ingest sources (the bearer token is never returned after create/rotate). */
  listEventSources: (): Promise<EventSource[]> => apiGet('/api/v1/event-sources'),

  /** Create a webhook source; the response `token` is shown once and only its hash is stored. */
  createEventSource: (body: {
    name: string;
    node_id?: string | null;
  }): Promise<{ id: string; token: string }> => apiPost('/api/v1/event-sources', { body }),

  /** Update a source's name / enabled / node binding. */
  updateEventSource: (
    id: string,
    body: { name: string; enabled: boolean; node_id?: string | null },
  ): Promise<void> => apiPut('/api/v1/event-sources/{id}', { path: { id }, body }),

  /** Replace a source's token; the new `token` is shown once. */
  rotateEventSourceToken: (id: string): Promise<{ token: string }> =>
    apiPost('/api/v1/event-sources/{id}/rotate-token', { path: { id } }),

  /** Delete a webhook source. */
  deleteEventSource: (id: string): Promise<void> =>
    apiDelete('/api/v1/event-sources/{id}', { path: { id } }),

  /** Event match rules (substring/regex → alert). With a node, only the rules that reach it: on
   *  every node, on one of its folders, or on the node itself (ADR-232). */
  listEventRules: (nodeId?: string): Promise<EventRule[]> =>
    apiGet('/api/v1/event-rules', { query: { node_id: nodeId } }),

  /** Create an event rule. */
  createEventRule: (body: EventRuleInput): Promise<{ id: string }> =>
    apiPost('/api/v1/event-rules', { body }),

  /** Update an event rule. */
  updateEventRule: (id: string, body: EventRuleInput): Promise<void> =>
    apiPut('/api/v1/event-rules/{id}', { path: { id }, body }),

  /** Delete an event rule. */
  deleteEventRule: (id: string): Promise<void> =>
    apiDelete('/api/v1/event-rules/{id}', { path: { id } }),

  /** Try a pattern against a sample message (compile errors returned in-band). */
  testEventRule: (body: {
    match_kind: 'substring' | 'regex';
    pattern: string;
    clear_pattern?: string | null;
    sample: string;
  }): Promise<EventRuleTestResult> => apiPost('/api/v1/event-rules/test', { body }),

  /** Received events, keyset-paged on `recorded_at` (newest first) with optional filters. */
  listEvents: (
    opts?: EventStatsFilter & {
      limit?: number;
      /** Keyset paging cursor — rows strictly older than this. Distinct from `start`/`end`, which
       *  bound the range being searched. */
      before?: string;
    },
  ): Promise<EventRow[]> =>
    apiGet('/api/v1/events', {
      query: {
        ...eventStatsQuery(opts ?? {}),
        limit: opts?.limit,
        before: opts?.before || undefined,
      },
    }),

  /** Categorical passive-event summary counts (kind/action/trap/source), ordered by count desc.
   *  Backed by the log store when enabled, else PostgreSQL — same filter as the event log. */
  getEventStats: (
    groupBy: 'kind' | 'action' | 'trap' | 'source',
    opts?: EventStatsFilter & { limit?: number },
  ): Promise<EventStatBucket[]> =>
    arm(
      apiGet('/api/v1/events/stats', {
        query: { ...eventStatsQuery(opts ?? {}), group_by: groupBy, limit: opts?.limit },
      }),
    ),

  /** Passive-event volume time series (counts per `bucketSecs` window; `splitKind` adds a per-kind
   *  breakdown). */
  getEventVolume: (
    opts?: EventStatsFilter & { bucketSecs?: number; splitKind?: boolean },
  ): Promise<EventTimeBucket[]> =>
    arm(
      apiGet('/api/v1/events/stats', {
        query: {
          ...eventStatsQuery(opts ?? {}),
          group_by: 'time',
          bucket_secs: opts?.bucketSecs,
          split: opts?.splitKind ? 'kind' : undefined,
        },
      }),
    ),

  // ── Flow analysis (ADR-031) — served only when a ClickHouse flow store is configured; the
  // endpoints 503 (`flow_unavailable`) otherwise. `from`/`to` are unix seconds. ──
  /** Bytes/packets over time per protocol (trend) for a node/window (proto filter applies). */
  getNodeFlowSeries: (
    nodeId: string,
    opts: { from: number; to: number } & FlowFilters,
  ): Promise<FlowPoint[]> =>
    apiGet('/api/v1/nodes/{node_id}/flow/series', {
      path: { node_id: nodeId },
      query: flowQuery(opts),
    }),

  /** Top source hosts by bytes. */
  getNodeFlowTopTalkers: (
    nodeId: string,
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowTalker[]> =>
    apiGet('/api/v1/nodes/{node_id}/flow/top-talkers', {
      path: { node_id: nodeId },
      query: flowQuery(opts),
    }),

  /** Top src→dst conversations by bytes. */
  getNodeFlowConversations: (
    nodeId: string,
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowConversation[]> =>
    apiGet('/api/v1/nodes/{node_id}/flow/conversations', {
      path: { node_id: nodeId },
      query: flowQuery(opts),
    }),

  /** Top destination ports by bytes. */
  getNodeFlowTopPorts: (
    nodeId: string,
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowPortAgg[]> =>
    apiGet('/api/v1/nodes/{node_id}/flow/top-ports', {
      path: { node_id: nodeId },
      query: flowQuery(opts),
    }),

  /** Traffic by IP protocol. */
  getNodeFlowProtocols: (
    nodeId: string,
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowProtoAgg[]> =>
    apiGet('/api/v1/nodes/{node_id}/flow/protocols', {
      path: { node_id: nodeId },
      query: flowQuery(opts),
    }),

  /** Top autonomous systems by bytes (`dir` = 'src' | 'dst', default 'dst'). */
  getNodeFlowTopAs: (
    nodeId: string,
    opts: { from: number; to: number; limit?: number; dir?: 'src' | 'dst' } & FlowFilters,
  ): Promise<FlowAsAgg[]> =>
    apiGet('/api/v1/nodes/{node_id}/flow/top-as', {
      path: { node_id: nodeId },
      query: flowQuery(opts),
    }),

  // ── Fleet-wide flow (all exporters) — the dashboard Traffic-flow widgets. Same shapes as the
  // per-node endpoints, no node scope; same 503 (`flow_unavailable`) gate. ──
  /** Fleet bytes/packets over time per protocol (trend). */
  getFlowSeries: (opts: { from: number; to: number } & FlowFilters): Promise<FlowPoint[]> =>
    apiGet('/api/v1/flow/series', { query: flowQuery(opts) }),

  /** Fleet top source hosts by bytes. */
  getFlowTopTalkers: (
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowTalker[]> => apiGet('/api/v1/flow/top-talkers', { query: flowQuery(opts) }),

  /** Fleet top src→dst conversations by bytes. */
  getFlowConversations: (
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowConversation[]> =>
    apiGet('/api/v1/flow/conversations', { query: flowQuery(opts) }),

  /** Fleet top destination ports by bytes. */
  getFlowTopPorts: (
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowPortAgg[]> => apiGet('/api/v1/flow/top-ports', { query: flowQuery(opts) }),

  /** Fleet traffic by IP protocol. */
  getFlowProtocols: (
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowProtoAgg[]> => apiGet('/api/v1/flow/protocols', { query: flowQuery(opts) }),

  /** Fleet top autonomous systems by bytes (`dir` = 'src' | 'dst', default 'dst'). */
  getFlowTopAs: (
    opts: { from: number; to: number; limit?: number; dir?: 'src' | 'dst' } & FlowFilters,
  ): Promise<FlowAsAgg[]> => apiGet('/api/v1/flow/top-as', { query: flowQuery(opts) }),

  /** Traffic per exporter node, most bytes first (the Flows screen, ADR-282). */
  getFlowExporters: (
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowExporterAgg[]> => apiGet('/api/v1/flow/exporters', { query: flowQuery(opts) }),

  /** Top flows, one row per exporter, source, destination, port and protocol (ADR-282). */
  getFlowTopFlows: (
    opts: { from: number; to: number; limit?: number } & FlowFilters,
  ): Promise<FlowDetail[]> => apiGet('/api/v1/flow/top-flows', { query: flowQuery(opts) }),

  /** Maintenance windows (nodes covered by an active one are in `maintenance` state). */
  listMaintenanceWindows: (): Promise<MaintenanceWindow[]> => apiGet('/api/v1/maintenance-windows'),

  /** Open one maintenance window over **each** of these nodes, in one request (ADR-124 Inc.11).
   *
   *  "This dozen, tonight" rarely follows a folder boundary, which is the case neither the
   *  folder-scoped window nor the single-node one serves.
   *
   *  ⚠️ `created` can be lower than `requested`: an id may name a node deleted since the page
   *  loaded, or one outside this token's scope. Show both numbers. */
  createMaintenanceWindows: (body: {
    node_ids: string[];
    name: string;
    starts_at: string;
    ends_at: string;
    /** The IANA zone the times were typed in (ADR-261); recorded, never used to place them. */
    time_zone?: string;
  }): Promise<{ requested: number; created: number }> =>
    apiPost('/api/v1/maintenance-windows/bulk', { body }),

  /** Create a maintenance window. Times are RFC 3339; scope mirrors thresholds plus `group_id`
   *  (a folder group, resolved recursively). */
  createMaintenanceWindow: (body: {
    name: string;
    scope_level: MaintenanceScopeLevel;
    scope_id: string;
    starts_at: string;
    ends_at: string;
    /** The IANA zone the times were typed in (ADR-261). */
    time_zone?: string;
  }): Promise<{ id: string }> => apiPost('/api/v1/maintenance-windows', { body }),

  /** Take nodes out of maintenance now, whatever covers them (ADR-261 Inc.4): every window naming
   *  them ends and they are carved out of what they inherit, in one transaction. */
  releaseFromMaintenance: (
    nodeIds: string[],
  ): Promise<{ requested: number; ended: number; released: number }> =>
    apiPost('/api/v1/maintenance/release', { body: { node_ids: nodeIds } }),

  /** Replace what a maintenance window says — name, target, bounds and zone, all of them
   *  (ADR-261 Inc.5). Whether it is switched on is left alone. `409` for the upgrade's window. */
  updateMaintenanceWindow: (
    id: string,
    body: {
      name: string;
      scope_level: MaintenanceScopeLevel;
      scope_id: string;
      starts_at: string;
      ends_at: string;
      time_zone?: string;
    },
  ): Promise<void> =>
    apiPut('/api/v1/maintenance-windows/{id}/definition', { path: { id }, body }),

  /** Enable/disable a maintenance window. */
  setMaintenanceWindowEnabled: (id: string, enabled: boolean): Promise<void> =>
    apiPut('/api/v1/maintenance-windows/{id}', { path: { id }, body: { enabled } }),

  /** Delete a maintenance window. */
  deleteMaintenanceWindow: (id: string): Promise<void> =>
    apiDelete('/api/v1/maintenance-windows/{id}', { path: { id } }),

  /** End an **active** maintenance window now. The row stays, as a record of the maintenance that
   *  actually happened, and reads as `ended` afterwards — the inventory tree's release for a
   *  window it can act on. `404` if the window is not currently active. */
  endMaintenanceWindow: (id: string): Promise<void> =>
    apiPost('/api/v1/maintenance-windows/{id}/end', { path: { id } }),

  /** Delete every *ended* maintenance window this account can see, and answer how many went.
   *  The browser sends only the discriminator: the server's clock decides what has ended and the
   *  caller's group scope decides which rows are eligible. */
  clearEndedMaintenanceWindows: (): Promise<{ deleted: number }> =>
    apiDelete('/api/v1/maintenance-windows', { query: { status: 'ended' } }),

  /** Nodes currently released from a maintenance window they only inherited. Fetched alongside the
   *  window list — a released node is not suppressed, so the tree needs both to be right. */
  listSuppressionExemptions: (): Promise<SuppressionExemption[]> =>
    apiGet('/api/v1/suppression-exemptions'),

  /** Release one node from the maintenance it *inherits* (its folder group, profile, a tag, or a
   *  fleet-wide window), or put it back. The rest of the group stays covered.
   *
   *  The browser sends no expiry: the server sizes the release to the coverage actually in force,
   *  so it can never outlive the window and quietly exclude the node from the next one. `400
   *  not_suppressed` when nothing is inherited — including when the only window *names* this node,
   *  which is ended directly instead. */
  setNodeMaintenanceExemption: (nodeId: string, exempt: boolean): Promise<void> =>
    apiPut('/api/v1/nodes/{node_id}/maintenance-exemption', {
      path: { node_id: nodeId },
      body: { exempt },
    }),

  /** The role-vs-privilege matrix: which permissions each role grants. Read-only (View). */
  listRoles: (): Promise<RoleMatrix> => apiGet('/api/v1/roles'),

  /** User accounts (metadata only; never the password hash). Requires admin (ManageUsers). */
  listUsers: (): Promise<UserSummary[]> => apiGet('/api/v1/users'),

  /** Create an account. The password is hashed server-side and never returned. `password` is
   *  required for a local account and refused for a service one
   *  (a machine account cannot sign in), so it is optional here and validated by the caller. */
  createUser: (body: {
    username: string;
    password?: string;
    role: Role;
    kind?: UserKind;
  }): Promise<{ id: string }> => apiPost('/api/v1/users', { body }),

  /** Delete a user account. Refused (409 `last_admin`) for the last admin. */
  deleteUser: (id: string): Promise<void> => apiDelete('/api/v1/users/{id}', { path: { id } }),

  /** Change a user's role. Refused (409 `last_admin`) when demoting the last admin. */
  setUserRole: (id: string, role: Role): Promise<void> =>
    apiPut('/api/v1/users/{id}/role', { path: { id }, body: { role } }),

  /** Limit an account to a set of node groups, or restore fleet-wide visibility with `'All'`.
   *  Revokes the account's sessions server-side — the scope is captured in the session token, so a
   *  live one would keep the old, wider view. Refused (409 `admin_is_unscoped`) for an admin, and
   *  (400) for a scope naming no groups or something that is not an existing group id. */
  setUserScope: (id: string, scope: Scope): Promise<void> =>
    apiPut('/api/v1/users/{id}/scope', { path: { id }, body: { scope } }),

  /** Enable or disable a user account. Refused (409 `last_admin`) when disabling the last
   *  admin that can still log in. A disabled account is kept for the audit trail. */
  setUserEnabled: (id: string, enabled: boolean): Promise<void> =>
    apiPut('/api/v1/users/{id}/enabled', { path: { id }, body: { enabled } }),

  /** Reset a user's password (hashed server-side; never echoed back). */
  setUserPassword: (id: string, password: string): Promise<void> =>
    apiPut('/api/v1/users/{id}/password', { path: { id }, body: { password } }),

  /** Change the signed-in account's own password (ADR-122). Takes no id — the account is the
   *  one in the bearer token, so this call cannot be aimed at anybody else.
   *
   *  🚨 **On success the caller is signed out**: every session of the account is revoked, this
   *  one included, so the stored token is dead the moment this resolves. The caller must clear
   *  the local session and send the operator to sign in again. */
  changeMyPassword: (currentPassword: string, newPassword: string): Promise<void> =>
    apiPut('/api/v1/auth/password', {
      body: { current_password: currentPassword, new_password: newPassword },
    }),

  /** Audit log page, newest first (admin-only).
   *
   *  `before` is the keyset cursor: pass the last row's `at` to fetch the next (older) page.
   *  `since`/`until` are a different thing — the window being searched — so a filtered scroll keeps
   *  its bounds while the cursor advances.
   *
   *  The filters are applied **server-side**. They used to narrow the loaded pages in the browser,
   *  which meant "last 30 days, DELETE only" examined the newest 100 rows and hid every older match.
   *  Build the query with `pages/auditQuery.ts::queryFor` so an unset filter is `undefined` and not
   *  the empty string, which the backend would reject as an unknown value. */
  listAudit: (query?: AuditQuery): Promise<AuditRow[]> => apiGet('/api/v1/audit', { query }),

  /** The caller's saved My Dashboard layout, or `null` if none saved yet (the client then uses
   *  its default). The body is opaque JSON — the client owns and migrates the widget shape
   *  (types in `dashboard/types`); the server stores it verbatim, scoped to the logged-in user. */
  getDashboard: (): Promise<unknown> => apiGet('/api/v1/dashboard'),

  /** Save (replace) the caller's My Dashboard layout. */
  putDashboard: (layout: unknown): Promise<{ ok: boolean }> =>
    apiPut('/api/v1/dashboard', { body: layout }),

  /** The global Shared Dashboard layout (one board shown to all users), or null until an admin
   *  has saved one. Open-read; the write side is admin-only. Same opaque-JSON contract. */
  getSharedDashboard: (): Promise<unknown> => apiGet('/api/v1/shared-dashboard'),

  /** Save (replace) the global Shared Dashboard layout. Admin only — a 403 means the caller's role
   *  may not change it (the change applies to every user). */
  putSharedDashboard: (layout: unknown): Promise<{ ok: boolean }> =>
    apiPut('/api/v1/shared-dashboard', { body: layout }),

  /** The public board's layout, or `null` when no admin has composed one (ADR-123).
   *
   *  🚨 The one API call an anonymous visitor may always make on a public deployment — without it
   *  there is no page to draw. It carries the board's shape and no monitoring data; each widget
   *  fetches its own content through a route that board had to open. */
  getPublicDashboard: (): Promise<unknown> => apiGet('/api/v1/public-dashboard'),

  /** Compose the public board. **Admin only** (`manage_system`), because what this board carries
   *  decides which API routes an unauthenticated request may reach. `route_count` is what the board
   *  now opens — the editor shows it rather than recomputing the derivation client-side. */
  putPublicDashboard: (layout: unknown): Promise<{ ok: boolean; route_count: number }> =>
    apiPut('/api/v1/public-dashboard', { body: layout }),

  /** Whether this deployment serves the public board anonymously, and how many routes that opens. */
  getPublicDashboardSwitch: (): Promise<{ enabled: boolean; route_count: number }> =>
    apiGet('/api/v1/settings/public-dashboard'),

  /** Turn anonymous viewing on or off. **Admin only** (`manage_system`) — a 403 means the caller's
   *  role may not remove authentication from the deployment. Audited. */
  setPublicDashboardEnabled: (
    enabled: boolean,
  ): Promise<{ enabled: boolean; route_count: number }> =>
    apiPut('/api/v1/settings/public-dashboard', { body: { enabled } }),

  /** The caller's saved WebUI preferences, or `null` if none saved yet (ADR-058). Opaque JSON on
   *  the same contract as the dashboard layout: the client owns the shape (`prefs/serverPrefs.ts`)
   *  and the server stores it verbatim, keyed by the signed-in account.
   *
   *  ⚠️ A core that predates ADR-058 answers a **bodyless 404**. Callers must treat 404/405 and a
   *  `null` body as the same thing — "keep the browser-local value" — and must not surface it. */
  getPreferences: (): Promise<unknown> => apiGet('/api/v1/preferences'),

  /** Save (replace) the caller's WebUI preferences. ⚠️ Every call writes an audit row (there is no
   *  per-route opt-out), so callers must debounce rather than save per input event. */
  putPreferences: (prefs: unknown): Promise<{ ok: boolean }> =>
    apiPut('/api/v1/preferences', { body: prefs }),

  /** The signed-in account's pins on the inventory tree (ADR-146): the pinned folder ids, and the
   *  pinned nodes as full rows — a pinned node usually sits in a folder the tree has not loaded. */
  getPins: (): Promise<Pins> => apiGet('/api/v1/pins'),

  /** Pin a node for the signed-in account. Repeating it is not an error; each call is audited. */
  pinNode: (nodeId: string): Promise<void> =>
    apiPut('/api/v1/pins/nodes/{node_id}', { path: { node_id: nodeId } }),

  /** Remove the signed-in account's pin on a node (204 whether or not it was there). */
  unpinNode: (nodeId: string): Promise<void> =>
    apiDelete('/api/v1/pins/nodes/{node_id}', { path: { node_id: nodeId } }),

  /** Pin a folder — Pinned only then shows it with everything beneath it. */
  pinGroup: (groupId: string): Promise<void> =>
    apiPut('/api/v1/pins/groups/{group_id}', { path: { group_id: groupId } }),

  /** Remove the signed-in account's pin on a folder. */
  unpinGroup: (groupId: string): Promise<void> =>
    apiDelete('/api/v1/pins/groups/{group_id}', { path: { group_id: groupId } }),

  /** The current principal (role). Requires a valid session. */
  me: (): Promise<AuthMe> => apiGet('/api/v1/auth/me'),

  /** Log in; stores the bearer token on success. */
  login: async (username: string, password: string): Promise<{ token: string; role: string }> => {
    const res = await apiPost('/api/v1/auth/login', { body: { username, password } });
    setToken(res.token);
    return res;
  },

  /** Replace the password an account was created with, and sign in (ADR-288). For the account
   *  `login` refused with `password_change_required`; stores the bearer token on success. */
  setInitialPassword: async (
    username: string,
    currentPassword: string,
    newPassword: string,
  ): Promise<{ token: string; role: string }> => {
    const res = await apiPost('/api/v1/auth/initial-password', {
      body: { username, current_password: currentPassword, new_password: newPassword },
    });
    setToken(res.token);
    return res;
  },

  /** Log out: revoke the token server-side (so it can't be reused), then forget it locally.
   *  The local clear always happens even if the network call fails — a best-effort revoke must
   *  never trap the user in a logged-in UI. */
  logout: async (): Promise<void> => {
    try {
      await apiPost('/api/v1/auth/logout');
    } catch {
      // Ignore: the token may already be invalid/expired; we still clear it locally below.
    }
    setToken(null);
  },

  // ── OIDC (external IdP login) ──
  /** Begin SSO: get the IdP authorization URL to redirect the browser to. */
  oidcAuthorize: (): Promise<{ authorize_url: string }> => apiGet('/api/v1/auth/oidc/authorize'),

  /** Complete SSO from the IdP redirect: exchange code+state for a session; stores the token. */
  oidcCallback: async (code: string, state: string): Promise<{ token: string; role: string }> => {
    const res = await apiPost('/api/v1/auth/oidc/callback', { body: { code, state } });
    setToken(res.token);
    return res;
  },

  // ── OIDC provider config (Settings ▸ Auth, ManageUsers) ──
  /** List configured OIDC providers (never includes the client_secret). */
  listOidcProviders: (): Promise<OidcProviderSummary[]> => apiGet('/api/v1/settings/oidc'),

  /** Create an OIDC provider. */
  createOidcProvider: (body: OidcProviderInput): Promise<{ id: string }> =>
    apiPost('/api/v1/settings/oidc', { body }),

  /** Update an OIDC provider (omit client_secret to keep the stored one). */
  updateOidcProvider: (id: string, body: OidcProviderInput): Promise<void> =>
    apiPut('/api/v1/settings/oidc/{id}', { path: { id }, body }),

  /** Delete an OIDC provider. */
  deleteOidcProvider: (id: string): Promise<void> =>
    apiDelete('/api/v1/settings/oidc/{id}', { path: { id } }),

  // ── LDAP/AD directory (Settings ▸ Auth, ManageUsers) — ADR-041 ──────────────────────────────
  /** The configured directory, or `{ config: null }` when none is saved. Never the bind password. */
  getLdapConfig: (): Promise<{ config?: LdapConfigView | null }> =>
    apiGet('/api/v1/settings/ldap'),

  /** Save the directory. **Omit** `bind_password` to keep the stored one — sending an empty string
   *  is rejected, because a blank bind password is an anonymous search rather than an absent one. */
  saveLdapConfig: (body: LdapConfigInput): Promise<void> =>
    apiPut('/api/v1/settings/ldap', { body }),

  /** Exercise the **saved** directory configuration. With a username it also reports that user's DN,
   *  groups and resolved role — without binding as them, so it is not a credential-testing proxy and
   *  cannot push anyone towards their domain's lockout threshold. */
  testLdapConfig: (username?: string): Promise<LdapTestResult> =>
    apiPost('/api/v1/settings/ldap/test', { body: { username: username ?? null } }),

  // ── Per-poller bus tokens + the site bundle (Settings ▸ Pollers, ManageSystem) — ADR-065 ───
  /** Issue a poller its own bus token and get back the whole archive its site needs — `.env`, the
   *  bus certificate, the composition and a README, as `tar.gz` bytes.
   *
   *  The response IS the token's only existence: only a digest is stored, so nothing can serve it
   *  again. Creates the inventory row when the poller has not connected yet, which is how a site is
   *  prepared before anything runs there. Returns the blob and the filename the server chose. */
  issuePollerToken: (
    id: string,
    body: { pool?: string; host?: string; port?: number; self_upgrade?: boolean },
  ): Promise<Download> =>
    fetchBlob(`/api/v1/pollers/${encodeURIComponent(id)}/token`, 'poller_token_failed', {
      method: 'POST',
      body: JSON.stringify(body),
      headers: { 'content-type': 'application/json' },
    }),

  /** Revoke a poller's token, returning it to the deployment-wide bootstrap secret. Not the same as
   *  deleting the poller — the inventory row, its anchor and its history stay. */
  revokePollerToken: (id: string): Promise<void> =>
    apiDelete('/api/v1/pollers/{id}/token', { path: { id } }),

  // ── The bus (Settings ▸ Pollers, ManageSystem) — ADR-065 ───────────────────────────────────
  /** The certificate remote pollers must pin, whether the bus is encrypted, and whether the switch
   *  below can be operated. Carries the certificate — public by construction, and the thing a site
   *  is handed — and never the private key. */
  getBus: (): Promise<BusStatus> => apiGet('/api/v1/settings/bus'),

  /** Reissue the bus certificate covering `names` (added to the deployment's internal defaults).
   *  The stored certificate changes immediately; the bus serves it only after it is restarted. */
  regenerateBusCert: (names: string[]): Promise<BusStatus> =>
    apiPost('/api/v1/settings/bus/certificate', { body: { names } }),

  /** Restart the bus so that it serves the stored certificate. Reissues nothing and changes no
   *  secret; like the switch below, this core restarts underneath the request. */
  restartBus: (): Promise<BusRestartAccepted> => apiPost('/api/v1/settings/bus/restart'),

  /** Turn acceptance of remote-site pollers on or off. The bus, core and the co-located poller are
   *  recreated, so monitoring stops for the duration and this core restarts — expect the request to
   *  return 202 and the connection to drop shortly after. The `poller_secret` in the response is
   *  shown once. */
  setBusRemote: (enabled: boolean, names: string[]): Promise<BusRemoteAccepted> =>
    apiPut('/api/v1/settings/bus/remote', { body: { enabled, names } }),

  // ── The plain HTTP API port (Settings ▸ API / MCP, ManageSystem) — ADR-044 Inc.4 ─────────────────
  /** Whether the API also answers over plain HTTP, on which port, and whether that can be changed. */
  getApiPort: (): Promise<ApiPortSettings> => apiGet('/api/v1/settings/api-port'),

  /** Open or close it. Core is recreated, so expect the 202 and then a dropped connection. */
  setApiPort: (httpOpen: boolean): Promise<ApiPortAccepted> =>
    apiPut('/api/v1/settings/api-port', { body: { http_open: httpOpen } }),

  // ── WebUI TLS certificate (Settings ▸ TLS, ManageConfig) — ADR-044 ─────────────────────────
  /** What the WebUI is serving, or `{ config: null }` before the first certificate exists.
   *  Includes the certificate chain — public by construction, and offered as a download — and never
   *  the private key. */
  getWebTls: (): Promise<WebTlsStatus> => apiGet('/api/v1/settings/tls'),

  /** Import a certificate and its key, both PEM. Live within seconds, nothing restarts. The server
   *  validates before it commits, so a rejection means nothing changed. */
  importWebTls: (certificate: string, privateKey: string): Promise<WebTlsStatus> =>
    apiPut('/api/v1/settings/tls', { body: { certificate, private_key: privateKey } }),

  /** Generate a new self-signed certificate for `names` (empty = the deployment's defaults).
   *  Replaces whatever is being served. */
  regenerateWebTls: (names: string[]): Promise<WebTlsStatus> =>
    apiPost('/api/v1/settings/tls/regenerate', { body: { names } }),

  // ── API tokens (Settings ▸ API / MCP, ManageUsers) — the MCP/API client credential (ADR-028) ──
  /** List API tokens (metadata only — never the raw token). */
  listApiTokens: (): Promise<ApiTokenSummary[]> => apiGet('/api/v1/api-tokens'),

  /** Create an API token; the response `token` is shown once and only its hash is stored. */
  createApiToken: (body: ApiTokenInput): Promise<CreatedApiToken> =>
    apiPost('/api/v1/api-tokens', { body }),

  /** Revoke (soft-delete) an API token. */
  revokeApiToken: (id: string): Promise<void> =>
    apiDelete('/api/v1/api-tokens/{id}', { path: { id } }),

  /** Delete a revoked API token's record for good (ADR-283); a live token answers 409. */
  deleteRevokedApiToken: (id: string): Promise<void> =>
    apiDelete('/api/v1/api-tokens/revoked/{id}', { path: { id } }),

  // ── Forwarding (Settings ▸ Forwarding, ManageConfig) — the passive-data tee (ADR-034) ──
  /** List forwarding destinations (never the stored secret). */
  listForwardDestinations: (): Promise<ForwardDestination[]> =>
    apiGet('/api/v1/forwarding/destinations'),

  /** Create a forwarding destination. */
  createForwardDestination: (body: ForwardDestinationInput): Promise<{ id: string }> =>
    apiPost('/api/v1/forwarding/destinations', { body }),

  /** Update a forwarding destination; omitting `community` keeps the stored one. */
  updateForwardDestination: (id: string, body: ForwardDestinationInput): Promise<void> =>
    apiPut('/api/v1/forwarding/destinations/{id}', { path: { id }, body }),

  /** Delete a forwarding destination. */
  deleteForwardDestination: (id: string): Promise<void> =>
    apiDelete('/api/v1/forwarding/destinations/{id}', { path: { id } }),

  /** Send one synthetic message to a destination. A transport failure comes back as
   *  `{ delivered: false, error }` (HTTP 200) — the configuration is the caller's, not a server
   *  fault, and the error text is what the admin needs to fix it. */
  testForwardDestination: (id: string): Promise<ForwardTestResult> =>
    apiPost('/api/v1/forwarding/destinations/{id}/test', { path: { id } }),

  /** Live forwarding counters + any online poller that cannot supply original bytes. */
  forwardingStatus: (): Promise<ForwardStatus> => apiGet('/api/v1/forwarding/status'),

  // ── AI-assisted RCA (ADR-029) — provider config is ManageConfig, generation is AckAlerts ──
  /** The active provider's configuration plus the selectable vendors. Never the credential. */
  getLlmConfig: (): Promise<LlmConfigResponse> => apiGet('/api/v1/llm/config'),

  /** Create or replace the provider configuration. Omit `api_key` to keep the stored one. */
  saveLlmConfig: (body: LlmConfigInput): Promise<void> => apiPut('/api/v1/llm/config', { body }),

  /** Send one minimal prompt to the **saved** configuration. Ignores `enabled`, so a provider can
   *  be validated before it is switched on. A provider failure is `{ ok: false, error }` on 200. */
  testLlmProvider: (): Promise<LlmTestResult> => apiPost('/api/v1/llm/test'),

  /** Explain one incident. Serves the cached report for identical evidence unless `force`. */
  createRca: (body: RcaRequestInput): Promise<RcaReport> => apiPost('/api/v1/rca', { body }),
};
