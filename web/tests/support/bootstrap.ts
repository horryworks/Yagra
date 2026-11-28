// SPDX-License-Identifier: AGPL-3.0-only
// The handful of responses the generator must not decide for itself, typed against the generated
// contract (ADR-052 decision 2). `satisfies` is the point: if a Rust handler changes one of these
// shapes, `tsc -p tsconfig.e2e.json` fails here instead of the walk quietly testing a fiction.

import type { components } from '../../src/api/schema';
import { defaultBodyFor, enumOf, MOCK_PREFIX, type Json } from './openapi';
import type { Override } from './mockApi';
import { everyWordIn, searchWords } from '../../src/lib/nodeSearch';

type Schemas = components['schemas'];

/**
 * An ordinary SNMP-polled device, for the specs that open a tab only such a node has.
 *
 * One copy: this was five byte-identical local helpers, and ADR-119 gave every one of them the
 * same second line to grow. `snmp_configured` is the reason it cannot stay generated — the
 * generator answers a boolean with `false`, which is a **ping-only** device, and a ping-only
 * device has no Interfaces tab to open. Seventeen tests failed on exactly that.
 *
 * Takes the id rather than owning one: each spec already declares its own `NODE_ID` for the URLs
 * it visits, and a fixture that hardcoded a different one would answer for a node the spec never
 * asks about.
 */
export function deviceNode(nodeId: string): Json {
  const body = defaultBodyFor(`/api/v1/nodes/${nodeId}`) as {
    kind: string;
    snmp_configured: boolean;
  };
  body.kind = 'device';
  body.snmp_configured = true;
  return body as unknown as Json;
}

/** The three ungrouped nodes the inventory tree is mocked with, in the order they are listed.
 *
 *  Exported because a spec that wants to say something about *moving between* nodes needs to know
 *  which node each row is — and answering `/api/v1/nodes/{node_id}` differently per node means
 *  naming the ids. Transcribing them into the spec would be a second copy of the fixture, drifting
 *  the moment this list grows a fourth row. The first is the generated body's own id, so it is
 *  filled in where the tree mock builds the list. */
export const TREE_SIBLING_IDS: [string, string, string] = [
  (defaultBodyFor('/api/v1/nodes/by-group') as { nodes: { id: string }[] }).nodes[0].id,
  '00000000-0000-4000-8000-0000000000b2',
  '00000000-0000-4000-8000-0000000000b3',
];

/** The Troubleshoot tool whose report the walk opens. Exported so `screens.ts` builds the URL from
 *  the same constant the mocked job carries — the report shell redirects a job whose `tool` does
 *  not match the route, so these two disagreeing is a silent redirect, not an error. */
export const REPORT_TOOL = 'anomaly';

/** Bootstrap answers — the responses whose generated default is schema-valid but says something
 *  the walk did not mean. Each entry names the thing the generator could not know. */
export const BOOTSTRAP_OVERRIDES: Record<string, Override> = {
  // The generator answers a boolean with `false`, which would leave `public_dashboard: false` and
  // `auth_available: false` — a deployment that gates reads but offers no way in. It is also where
  // the two optional-subsystem switches live: with `rca_enabled`/`flow_enabled` false, the AI and
  // flow screens render their "not configured" notice and the walk would call that a pass.
  '/api/v1/config': {
    public_dashboard: false,
    auth_available: true,
    sso_enabled: false,
    rca_enabled: true,
    flow_enabled: true,
    default_poll_interval_secs: 300,
  } satisfies Schemas['ClientConfig'] as unknown as Json,

  // Pins (ADR-146). The generator fills `group_ids` with a placeholder id and `nodes` with its sample
  // row — the same id the tree mock's first ungrouped sibling carries — so every walk would start on
  // an account that had pinned something nobody pinned, with a mark on a row other specs count. An
  // account with no pins is the honest start; `treePinned.spec.ts` brings its own.
  '/api/v1/pins': { group_ids: [], nodes: [] } satisfies Schemas['Pins'] as unknown as Json,

  // The tags nodes carry (ADR-259 Inc.2). The generator answers one tag named `string`, which is
  // also what it puts on the sample routing rule — so the rule's tag would read as carried and the
  // "no node" mark could never be seen. Two real-looking tags, neither the rule's, give the picker
  // something to offer and leave the rule's tag marked.
  '/api/v1/node-tags': {
    // Since ADR-263 each row also says where the tag is named, and a tag only a rule names is
    // listed with `nodes` 0: `string` is the sample rule's, so the Tags screen has that row too.
    tags: [
      { tag: 'APAC', nodes: 5, own: 2, folders: 1, refusals: 0, rules: 0, exceptions: 0, registered: true },
      { tag: 'TeamA', nodes: 3, own: 3, folders: 0, refusals: 1, rules: 0, exceptions: 1, registered: false },
      { tag: 'string', nodes: 0, own: 0, folders: 0, refusals: 0, rules: 1, exceptions: 0, registered: false },
      // Registered by name and carried by nothing (ADR-263 Inc.2).
      { tag: 'TeamC', nodes: 0, own: 0, folders: 0, refusals: 0, rules: 0, exceptions: 0, registered: true },
    ],
    reach: 3,
    // The zones the reached nodes keep time in (ADR-262 decision 11): one site zone and the
    // default, so the line under a rule's times has both shapes to draw.
    reach_zones: [
      { zone: 'Asia/Tokyo', nodes: 2, default: false },
      { zone: 'UTC', nodes: 1, default: true },
    ],
  } satisfies Schemas['NodeTags'] as unknown as Json,

  // The registered tags the tag fields suggest (ADR-263 Inc.2): the two the list above marks.
  '/api/v1/registered-tags': { tags: ['APAC', 'TeamC'] } satisfies Schemas['RegisteredTags'] as unknown as Json,

  // What is not being watched (ADR-227). The generator answers every integer with `1`, which reads
  // as "the one pool-polled node has no live poller" — the shell's nothing-is-polled sentence on
  // every screen the walk visits. A fleet that is fully watched is the honest start.
  '/api/v1/fleet/watch': {
    no_live_poller: 0,
    no_recent_data: 0,
    pool_polled: 1,
    pollers_known: true,
  } satisfies Schemas['FleetWatch'] as unknown as Json,

  // The sweep limit (ADR-219). The generator answers every integer with `1`, so the Discovery page
  // would read a one-address limit and mark its pre-filled targets as over it — a deployment no
  // one ships. 4096 and its band are what a fresh database answers.
  '/api/v1/settings/neighbors': {
    ...(defaultBodyFor('/api/v1/settings/neighbors') as object),
    scan_max_targets: 4096,
    scan_max_targets_min: 1,
    scan_max_targets_max: 65536,
  } as unknown as Json,

  // 🚨 The generator answers a boolean with `false`, and since ADR-119 one of this body's booleans
  // decides how many tabs the node-detail screen has: `snmp_configured: false` is a ping-only
  // device, which is offered four tabs instead of six. Left generated, the route walk would visit
  // the *narrowest* node page in the app and never render Interfaces or Neighbors — passing, while
  // silently no longer covering the screens it was written for.
  //
  // So the walk's node is SNMP-polled. `nodeTabs.spec.ts` overrides this back to `false` for the
  // ping-only half of its matrix, which is where that case belongs: there it is the subject, here
  // it would be an accident. Patch the generated body rather than hand-writing one.
  '/api/v1/nodes/{node_id}': (() => {
    const body = defaultBodyFor('/api/v1/nodes/{node_id}') as { snmp_configured: boolean };
    body.snmp_configured = true;
    return body as unknown as Json;
  })(),

  // 🚨 `Role`'s enum is ordered least → most privileged (`["viewer","operator","admin"]`), so the
  // generator's "take the first member" rule hands the walk a **viewer** — and roughly fifteen
  // Settings screens then render a permission notice instead of their content. Every one of them
  // would still be green. This single line is the difference between walking the app and walking
  // its refusals.
  //
  // 🚨 `kind` is the second trap in the same object, and it fails the other way round. The account
  // badge draws "Change my password" only for a `local` account (ADR-122), so leaving `kind` out
  // makes that item silently absent — and the walk would then be asserting a two-item menu while
  // the product ships a three-item one. It is not the RBAC-shaped failure above (nothing goes
  // blank); it is a control the walk can never see.
  '/api/v1/auth/me': {
    username: `${'ymock-'}e2e`,
    role: 'admin',
    scope: 'All',
    kind: 'local',
  } satisfies Schemas['AuthMe'] as unknown as Json,

  // 🚨 The same trap as `/auth/me`, one step further along. Since ADR-056 Inc.2 every write
  // control asks `useCan`, which reads this matrix and looks the caller's role up in it — and the
  // generator emits **one** `RoleInfo`, keyed `viewer` (the first enum member) granting `["view"]`.
  // The walk signs in as `admin`, finds no row for it, and every `+ Add`, edit and delete in the
  // app disappears — with every screen still green, because they all still render.
  //
  // Built from the document's own enums rather than transcribed: this fixture is not the RBAC
  // model (that lives in `rbac.rs` and is tested there), it is "the walk's caller may do
  // everything", which is what patching `/auth/me` to `admin` already said.
  '/api/v1/roles': (() => {
    const perms = enumOf('Permission');
    return {
      permissions: perms.map((key) => ({
        key,
        label: `${MOCK_PREFIX}${key}`,
        description: `${MOCK_PREFIX}description`,
      })),
      roles: enumOf('Role').map((key) => ({
        key,
        label: `${MOCK_PREFIX}${key}`,
        description: `${MOCK_PREFIX}description`,
        builtin: true,
        permissions: perms,
      })),
    } as unknown as Json;
  })(),

  // 🚨 The generated body has **no poller row at all** — `ComponentKind`'s enum is ordered
  // `["core","poller"]`, so the generator's "take the first member" rule builds a components list
  // that is one core and nothing else. Every per-poller thing Settings ▸ Upgrade draws (the pool,
  // the site's own progress, and since ADR-051 Inc.7 the warning that a site has not said an
  // upgrade is safe there) is therefore unreachable, on a screen the walk otherwise passes.
  //
  // So one remote site is appended to the generated list rather than replacing it, and it carries
  // the Inc.7 warning, so the per-poller cells are rendered and measured at all rather than the
  // screen passing over a components list with no site in it. The generated core row is kept — the
  // route walk wants a visible `ymock-` string here. `sitePrep.spec.ts` is what reads the warning.
  '/api/v1/system/upgrade': (() => {
    const body = defaultBodyFor('/api/v1/system/upgrade') as unknown as Schemas['UpgradeStatusResponse'];
    body.components = [
      ...body.components,
      {
        id: 'edge-tokyo-1',
        kind: 'poller',
        pool: 'tokyo',
        version: '0.3.3',
        upgradable: true,
        reason: null,
        co_located: false,
        moves_back: false,
        live_in_pool: 2,
        needs_site_prep: true,
        progress: null,
      },
    ];
    return body as unknown as Json;
  })(),
  // Schema-valid, domain-invalid: `promoted_node_id` is "the node this address became once it is
  // monitored", and the generator fills every nullable uuid. So every discovered endpoint arrived
  // already-monitored and the table — which filters to unmonitored by default, and always has —
  // rendered "0 endpoints" while the summary above it counted them. Patching the generated body
  // rather than hand-writing one keeps the fixture tied to the schema.
  '/api/v1/discovered-endpoints': (() => {
    const body = defaultBodyFor('/api/v1/discovered-endpoints') as {
      endpoints: { promoted_node_id: string | null }[];
    };
    for (const e of body.endpoints) e.promoted_node_id = null;
    return body as unknown as Json;
  })(),

  // The same trap as `promoted_node_id`, on the other side: the generator fills every nullable
  // uuid, so the one group it invents claims a **parent that does not exist**. Every consumer
  // builds the folder forest by walking down from `parent_id === null` (`lib/nodeTree.ts`
  // `groupOptions`, the inventory tree), so the single group is unreachable and every folder-group
  // picker in the app renders with nothing but its placeholder — a `<select>` that is present,
  // correct, and empty. Patch the generated body rather than hand-writing one.
  // The metric picker (ADR-075 Inc.4) joins this catalog against the translated meanings, and the
  // generator gives it one row with an invented name — enough to prove a list renders, and unable
  // to prove any of the three things that actually matter. So three rows, one per behaviour:
  //
  //  - `if_oper_status` — a gauge the app has a sentence for. Proves the join.
  //  - `if_hc_in_octets` — a counter. Must NOT be offered: `POST /thresholds` refuses one, and
  //    dropping it is the reason this control removes an error rather than just looking nicer.
  //  - `ymock_widget_temp` — a name nothing explains, standing in for an operator's own metric.
  //    Proves the fallback renders its OID instead of a blank line.
  // The metric picker (ADR-075 Inc.4) joins this catalog against the translated meanings, and the
  // generator gives it one row with an invented name — enough to prove a list renders, and unable
  // to prove any of the three things that actually matter. So the generated row is **kept** (the
  // route walk demands a visible `ymock-` string on Settings ▸ MIB repository, and a hand-written
  // body would have removed it) and three are added, one per behaviour:
  //
  //  - `if_oper_status` — a gauge the app has a sentence for. Proves the join.
  //  - `if_hc_in_octets` — a counter. Must NOT be offered: `POST /thresholds` refuses one, and
  //    dropping it is the reason this control removes an error rather than just looking nicer.
  //  - `ymock_widget_temp` — a name nothing explains, standing in for an operator's own metric.
  //    Proves the fallback renders its OID instead of a blank line.
  //
  // ⚠️ The names are real ones on purpose. A metric name is `[a-zA-Z_:][a-zA-Z0-9_:]*`, so the
  // generator's `ymock-…` spelling is not one a device could ever carry, and the counter case in
  // particular has to be a name the product genuinely treats as a counter.
  '/api/v1/mib-catalog': [
    ...(defaultBodyFor('/api/v1/mib-catalog') as Json[]),
    {
      id: '00000000-0000-4000-8000-0000000000a1',
      metric_name: 'if_oper_status',
      oid: '1.3.6.1.2.1.2.2.1.8',
      collection: 'table',
      metric_kind: 'gauge',
      vendor: null,
      description: null,
    },
    {
      id: '00000000-0000-4000-8000-0000000000a2',
      metric_name: 'if_hc_in_octets',
      oid: '1.3.6.1.2.1.31.1.1.1.6',
      collection: 'table',
      metric_kind: 'counter',
      vendor: null,
      description: null,
    },
    {
      id: '00000000-0000-4000-8000-0000000000a3',
      metric_name: 'ymock_widget_temp',
      oid: '1.3.6.1.4.1.99999.1.1',
      collection: 'scalar',
      metric_kind: 'gauge',
      vendor: 'Ymock device health',
      description: null,
    },
  ],

  // Two nullable fields the generator fills. `parent_id` is explained above the MIB catalog entry:
  // the one folder would hang under a parent that does not exist and be unreachable. `origin` is
  // the same rule meeting a nullable enum (ADR-164 Inc.7) — it takes the first member, so every
  // folder arrives made by the Meraki integration and every tree in the walk is badged. A tree
  // where everything is marked says nothing; `groupOrigin.spec.ts` brings the marked ones.
  '/api/v1/node-groups': (() => {
    const body = defaultBodyFor('/api/v1/node-groups') as {
      parent_id: string | null;
      origin: Schemas['GroupOrigin'] | null;
    }[];
    for (const g of body) {
      g.parent_id = null;
      g.origin = null;
    }
    return body as unknown as Json;
  })(),

  // A nullable object and an array the generator fills (ADR-164 decision 18). Left alone, every node in
  // the walk would arrive saying "the Meraki API is not answering — this state is the last one
  // collected", and every Meraki organization would arrive with a collect failing. A walk where
  // everything is marked says nothing; `collectionFault.spec.ts` brings the ones that are.
  // The availability graph (ADR-223) draws only an answer for the period it asked for, and the
  // generator cannot know that the `period` echoed back must be the one in the query, or that the
  // window has to end now — its answer would leave the strip empty and the walk would call that a
  // pass. One 65-minute outage ending at the last local noon, so the bars carry red as well as
  // green — and it lies inside one day's bar whatever time the suite runs. "Two hours ago" crossed
  // midnight between 00:55 and 02:00 and drew two red bars.
  '/api/v1/nodes/{node_id}/availability': (url: URL) => {
    const lengths: Record<string, number> = { '24h': 1, '7d': 7, '30d': 30, '90d': 90 };
    const period = url.searchParams.get('period') ?? '30d';
    const now = Date.now();
    const from = now - (lengths[period] ?? 30) * 86_400_000;
    const noon = new Date(now);
    noon.setHours(12, 0, 0, 0);
    const lastNoon = noon.getTime() <= now ? noon.getTime() : noon.getTime() - 86_400_000;
    return {
      node_id: url.pathname.split('/')[4],
      period,
      from_unix_ms: from,
      to_unix_ms: now,
      spans: [{ kind: 'down', from_unix_ms: lastNoon - 3_900_000, to_unix_ms: lastNoon }],
      up_secs: Math.round((now - from) / 1000) - 3_900,
      down_secs: 3_900,
      maintenance_secs: 0,
      no_record_secs: 0,
      outages: 1,
      availability_pct: 99.5,
    };
  },
  '/api/v1/nodes/{node_id}/status': (() => {
    const body = defaultBodyFor('/api/v1/nodes/{node_id}/status') as {
      collection_fault: unknown;
    };
    body.collection_fault = null;
    return body as unknown as Json;
  })(),
  // A credential's `kind` is a plain string in the document, so the generator fills it with a mock
  // string no build knows — and Credentials & secrets files an unknown kind under its Other tab
  // (ADR-205 Inc.1), leaving the default SNMP tab empty. Give the rows real kinds, one per tab.
  '/api/v1/credentials': (() => {
    const body = defaultBodyFor('/api/v1/credentials') as { kind: string }[];
    const kinds = ['snmp_v2c', 'http_auth', 'meraki_api'];
    body.forEach((c, i) => {
      c.kind = kinds[i % kinds.length];
    });
    return body as unknown as Json;
  })(),
  '/api/v1/meraki/orgs': (() => {
    const body = defaultBodyFor('/api/v1/meraki/orgs') as { collect_failures: unknown[] }[];
    for (const org of body) org.collect_failures = [];
    return body as unknown as Json;
  })(),
  // The same shape again (ADR-170 Inc.4): the generator fills each gap's nullable `intentional`, so
  // every gap arrived marked — and the screen opens on the "Gaps" tab, which lists only unmarked
  // ones, so it rendered nothing while `gap_count` said 1. Unmarked is the state a site opens in.
  '/api/v1/prefix-gaps': (() => {
    const body = defaultBodyFor('/api/v1/prefix-gaps') as unknown as Schemas['PrefixGapSitesView'];
    for (const site of body.sites) {
      for (const gap of site.gaps) gap.intentional = null;
      site.intentional_count = 0;
      site.status = 'gaps';
    }
    return body as unknown as Json;
  })(),

  // 🚨 **Search mode answers the term, as core does** (ADR-258). The tree used to re-judge the
  // search page against each node's name, so a mock that ignored `search=` was harmless; since the
  // tree takes the server's answer as the matches, a mock that returns its generated node for every
  // term puts that node on screen under any search. Every word must be in the name or the address;
  // folders and port addresses are core's to resolve and are not modelled here.
  '/api/v1/nodes': (url) => {
    const body = defaultBodyFor('/api/v1/nodes') as Schemas['NodePage'];
    const words = searchWords(url.searchParams.get('search') ?? '') ?? [];
    if (words.length === 0) return body as unknown as Json;
    const nodes = body.nodes.filter((n) => everyWordIn(words, [n.name, n.address ?? '']));
    return { ...body, nodes, next_cursor: null } as unknown as Json;
  },

  // The generator answers a list with **one** item, which is enough for every screen that renders
  // rows and not enough for the one that operates on a *range* of them. Ctrl / Shift assemble a
  // working set across the inventory tree (ADR-124), and a Shift range cannot go wrong without a
  // row between its two ends — with one node, `treeMultiSelect.spec.ts` would have had two clicks
  // and nowhere to spend them.
  //
  // ⚠️ **The tree does not read `/api/v1/nodes`.** It fetches per container through
  // `/nodes/by-group` (`useLazyGroupMembers`), one call per open folder plus one for the ungrouped
  // bucket — and every one of them lands on the same mock. So the answer has to depend on the
  // query: three ungrouped siblings, and nothing for a folder. Returning the same three to both
  // would put the same node id in the flat row list twice, which is a broken tree, not a bigger one.
  '/api/v1/nodes/by-group': (url) => {
    const body = defaultBodyFor('/api/v1/nodes/by-group') as Schemas['GroupNodes'];
    // 🚨 **`answered` has to mirror the real contract, not the generator's sample** (ADR-125). It is
    // the echo that tells the client "this core understood `groups=`", and the client refuses to
    // attribute rows to a folder the echo does not name. The generated body carries a placeholder
    // set unrelated to the request, which made every folder look un-answered — and an un-answered
    // folder is neither loaded nor failed, so the tree re-queued it forever. That is what this
    // branch exists to get right, and it is why the batch form is spelled out here at all.
    const batch = url.searchParams.get('groups');
    if (batch) {
      return {
        nodes: [],
        truncated: false,
        answered: batch.split(',').filter(Boolean),
      } as unknown as Json;
    }
    // ⚠️ The single-group form carries NO echo — that absence is what an older core looks like, and
    // a mock that always sent one could never exercise the fallback.
    delete (body as { answered?: unknown }).answered;
    if (url.searchParams.get('group')) return { ...body, nodes: [] } as unknown as Json;
    const first = { ...body.nodes[0], group_id: null, sort_order: 1 };
    body.nodes = [
      first,
      { ...first, id: TREE_SIBLING_IDS[1], name: `${first.name}-b`, sort_order: 2 },
      { ...first, id: TREE_SIBLING_IDS[2], name: `${first.name}-c`, sort_order: 3 },
    ];
    return body as unknown as Json;
  },

  // One level of the network map (ADR-191). Three things the generator cannot know:
  //
  //  - **`group` is the level the URL asked for.** The page refuses an answer about another level
  //    (it would draw the previous level under the new breadcrumb), and the generated body names an
  //    arbitrary folder, so the whole-network screen waited on it forever.
  //  - **An edge's ends are the ids of boxes in the same answer.** Generated ids point nowhere, so
  //    the layout drops every line and every node with it (an unlinked node is counted, not drawn).
  //  - **`overflow` is false.** A generated `true` is the "too large to draw" notice, not a map.
  //  - **`placement` is empty.** A generated row names a box the level does not draw, and would put
  //    "Auto layout" (ADR-274) on every walk of the map for a placement that moves nothing.
  '/api/v1/topology/map': (url) => {
    const body = defaultBodyFor('/api/v1/topology/map') as unknown as Schemas['MapLevel'];
    const group = url.searchParams.get('group');
    body.group = group ? { id: group, name: body.group?.name ?? 'ymock-level' } : null;
    body.overflow = false;
    const node = body.nodes[0];
    const folder = body.folders[0];
    if (node && folder && body.edges[0]) {
      body.edges = [
        {
          ...body.edges[0],
          id: `node:${node.id}|folder:${folder.id}`,
          a: { kind: 'node', id: node.id },
          b: { kind: 'folder', id: folder.id },
        },
      ];
    }
    body.stubs = [];
    body.placement = [];
    return body as unknown as Json;
  },

  // Two things at once, both invisible to the schema:
  //
  //  - **Lifecycle enums are declared in lifecycle order**, so "the first member" is always the
  //    state a thing is in before it has done anything — `queued`. A Troubleshoot report loads its
  //    findings only once the run is `done`, so every report screen rendered its idle note. Any
  //    screen keyed off a terminal state has this trap; the enum's own ordering is the tell.
  //  - **`tool` is a bare string on the wire**, and the report shell redirects a job belonging to
  //    another tool to the report that can read it — falling back to the catalog for a tool this
  //    build has no report for. `ymock-tool` is exactly that, so the screen bounced. That is the
  //    app being right (`fix(web)`'s self-correcting links), and the mock being wrong.
  '/api/v1/analysis/jobs/{id}': (url) => {
    const body = defaultBodyFor(url.pathname) as {
      state: Schemas['AnalysisJobState'];
      tool: string;
    };
    body.state = 'done';
    body.tool = REPORT_TOOL;
    return body as unknown as Json;
  },

  // The generator fills every `date-time` field, including the nullable ones — so every token it
  // hands the walk is already **revoked**, and `ApiTokensPage` renders no action control on a
  // revoked row. The screen was therefore green while showing a list nobody can act on, which is
  // the same shape as the `/auth/me` and `/roles` entries above: schema-valid, and not the state
  // the walk meant to be looking at. Found by ADR-088's row-menu check reporting "no ⋮ trigger".
  '/api/v1/api-tokens': (url) => {
    const body = defaultBodyFor(url.pathname) as { revoked_at: string | null }[];
    for (const row of body) row.revoked_at = null;
    return body as unknown as Json;
  },

  // ADR-139. The generator answers a list with one item, so a scan comes back with one candidate
  // and one "already in the tree" match — and nothing ties the match to the candidate, or keeps
  // them apart. Either way the walk sees only one kind of row: every row greyed out (the checkbox,
  // name input and pickers of an importable row never rendered), or no greyed row at all (the badge
  // and the link to the node never measured). So two candidates, and the match names the first.
  '/api/v1/discovery/scan/{id}': (url) => {
    const body = defaultBodyFor(url.pathname) as unknown as Schemas['ScanView'];
    const [first] = body.candidates;
    body.candidates = [
      first,
      { ...first, address: '192.0.2.20', sysname: `${MOCK_PREFIX}importable` },
    ];
    body.existing = body.existing
      .slice(0, 1)
      .map((m) => ({ ...m, address: first.address, outside_scope: false }));
    return body as unknown as Json;
  },
};
