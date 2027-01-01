// SPDX-License-Identifier: AGPL-3.0-only
// Neighbors tab of the unified node detail (ADR-038): what this device currently sees on its ports
// (CDP/LLDP) and when that last changed.
//
// Two sections, because they answer different questions: the table is "what is plugged in where
// right now", the timeline below it is "when did that change". The timeline is normally empty —
// adjacency is recorded append-on-change, so a rack nobody is repatching writes nothing. That is
// the feature, not a gap, and the empty state says so.
//
// An unmonitored neighbour can be added from its opened row (ADR-179 Inc.3): the same Detect →
// Monitor cell as Discovery ▸ Unregistered devices, or — for a device a wireless controller or a
// Meraki organization already lists — the way that manager adds it. `setupMode` decides which.
//
// All judgement (what counts as a change, why the table is empty, how a peer is labelled) lives in
// the neighbors.ts beside this file: Vitest only runs `src/**/*.test.ts`, so a test written here
// would never execute (testing.md).

import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { Link } from 'react-router-dom';
import { api, errMsg } from '../../services/api';
import { relativeTime } from '../../lib/format';
import { useRefreshTick } from '../../lib/refreshTick';
import type {
  CredentialSummary,
  CurrentNeighbors,
  Neighbor,
  NeighborChange,
  NodeDetail as NodeDetailData,
  NodeGroup,
  ProfileSummary,
} from '../../types/api';
import { useCan } from '../../store';
import { usePrefsStore } from '../../prefs';
import { isSnmpCredentialKind } from '../../lib/credentialKinds';
import { initialCredentialIds } from '../../pages/discoveryScans';
import { useEndpointSetup, type SetupTarget } from '../../lib/useEndpointSetup';
import { EndpointSetupCell } from '../discovery/EndpointSetupCell';
import { CredentialPicker } from '../ui/CredentialPicker';
import { FieldGroup, Fields } from '../ui/FormLayout';
import { EndpointDestination } from '../discovery/EndpointDestination';
import {
  DEFAULT_SETUP_DESTINATION,
  type SetupDestination,
} from '../../pages/discoveredEndpoints';
import { Button } from '../ui/Button';
import { DataTable, type Column } from '../ui/DataTable';
import { ListToolbar } from '../../components/ui/ListToolbar';
import { useClientFilters } from '../../lib/useClientFilters';
import { useClientSort } from '../../lib/useClientSort';
import { neighborFilters } from './tabFilters';
import { nodeTabFilterPrefix } from './tabs';
import {
  diffNeighbors,
  setupMode,
  setupName,
  shouldLoadSetupCatalog,
  emptyReason,
  neighborAddressState,
  neighborCapabilities,
  neighborDetails,
  neighborKey,
  neighborLookups,
  peerLabel,
  peerNodePath,
  peerMatch,
  peerOf,
  setupBlockedReason,
  sharedPeersOf,
  peerSecondary,
  platformCell,
  type NeighborDiffRow,
  type NeighborLookups,
  type SetupBlockedReason,
  type NeighborSetupMode,
  alsoClaimed,
  type AlsoClaimed,
} from './neighbors';
import { merakiOrgPath, nodeHref } from '../../lib/entityHref';
import { ScreenLink } from '../ui/ScreenLink';
import { InfoPress } from '../ui/InfoTip';
import { Facts } from '../ui/Facts';
import { SectionHead } from '../ui/Section';
import { Stack } from '../ui/Page';
import { ArrowRightIcon, CheckIcon } from '../ui/icons';
import './NeighborsTab.css';

/** How many history rows to load. Adjacency changes are rare, so one page is almost always all of
 *  it; the endpoint is keyset-paged and this tab deliberately does not offer "load more" until a
 *  fleet is seen that needs it. */
const HISTORY_LIMIT = 50;

interface Props {
  node: NodeDetailData;
}

export function NeighborsTab({ node }: Props) {
  const { t } = useTranslation('nodes');
  const tick = useRefreshTick();
  const [current, setCurrent] = useState<CurrentNeighbors | null>(null);
  const [history, setHistory] = useState<NeighborChange[]>([]);
  const [collectionEnabled, setCollectionEnabled] = useState(true);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Bumped after a neighbour is added, so its row reads as monitored without waiting for the tick.
  const [reloads, setReloads] = useState(0);
  // Client-side: one device has neighbours in the dozens, and the tab already has them all.

  useEffect(() => {
    let cancelled = false;
    Promise.all([
      api.getNeighbors(node.id),
      api.listNeighborHistory(node.id, { limit: HISTORY_LIMIT }),
    ])
      .then(([cur, page]) => {
        if (cancelled) return;
        setCurrent(cur);
        setHistory(page.changes);
        setError(null);
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(errMsg(e, t('neighbors.err.load')));
      })
      .finally(() => {
        if (!cancelled) setLoaded(true);
      });
    return () => {
      cancelled = true;
    };
  }, [node.id, tick, reloads, t]);

  // Whether collection is on is a deployment-wide fact, so it is fetched once rather than on every
  // refresh tick — and a failure here must not blank the tab, only make the empty state vaguer.
  useEffect(() => {
    let cancelled = false;
    api
      .getNeighborSettings()
      .then((s) => {
        if (!cancelled) setCollectionEnabled(s.enabled);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);

  const neighbors = current?.neighbors.neighbors ?? [];
  const reason = loaded ? emptyReason(collectionEnabled, current) : null;
  // What the server said about each address and MAC (ADR-180), indexed once per response.
  const lookups = useMemo(() => neighborLookups(current), [current]);
  // One row open at a time; clicking it again closes it (ADR-073's "anything selected can be
  // un-selected").
  const [openKey, setOpenKey] = useState<string | null>(null);

  // ── Adding an unmonitored neighbour (ADR-179 Inc.3) ──
  // Every control is a write, so none is drawn without the permission (ADR-056).
  const canConfig = useCan('manage_config');
  const [profiles, setProfiles] = useState<ProfileSummary[]>([]);
  const [creds, setCreds] = useState<CredentialSummary[]>([]);
  const [probeCredIds, setProbeCredIds] = useState<string[]>([]);
  const [catalogAsked, setCatalogAsked] = useState(false);
  // Where Monitor puts a device, and the folders to choose from (ADR-179 Inc.8). The root by
  // default, as on Discovery — and the line over Monitor says so when no range took it (decision 2).
  const [groups, setGroups] = useState<NodeGroup[]>([]);
  const [destination, setDestination] = useState<SetupDestination>(DEFAULT_SETUP_DESTINATION);
  // A setup panel has been drawn. On a phone it opens inside a card — from its button or from
  // "Show details" — and no table row is ever opened, so the open row alone cannot say it.
  const [setupShown, setSetupShown] = useState(false);
  const markSetupShown = useCallback(() => setSetupShown(true), []);
  // Rows added from here, by neighbour key → the name they were added under.
  const [added, setAdded] = useState<Record<string, string | null>>({});
  const [apBusy, setApBusy] = useState<string | null>(null);
  const [apError, setApError] = useState<string | null>(null);
  const setup = useEndpointSetup({ profiles, creds, probeCredIds, destination, groups });

  // Profiles and credentials are read the first time a row is opened or a setup panel drawn, not
  // with the tab: most visits add nothing. A credential list this caller may not read degrades to
  // "nothing to try", as on Discovery.
  useEffect(() => {
    if (
      !shouldLoadSetupCatalog({
        canConfig,
        rowOpen: openKey != null,
        setupShown,
        alreadyAsked: catalogAsked,
      })
    )
      return;
    setCatalogAsked(true);
    api.listProfiles().then(setProfiles).catch(() => undefined);
    api.listNodeGroups().then(setGroups).catch(() => undefined);
    api
      .listCredentials()
      .then((list) => {
        setCreds(list);
        // Discovery's own starting point: the remembered ticks in the stored try order, else every
        // SNMP credential. A Detect here remembers its ticks, never its order (ADR-205 Inc.4).
        setProbeCredIds(initialCredentialIds(usePrefsStore.getState().discoveryScan, list));
      })
      .catch(() => undefined);
  }, [canConfig, openKey, setupShown, catalogAsked]);
  const snmpCreds = creds.filter((c) => isSnmpCredentialKind(c.kind));

  const markAdded = (key: string, name: string | null) => {
    setAdded((cur) => ({ ...cur, [key]: name }));
    setReloads((r) => r + 1);
  };

  const importAp = (key: string, apId: string, name: string | null) => {
    setApBusy(key);
    setApError(null);
    api
      .importWirelessAp(apId)
      .then(() => markAdded(key, name))
      .catch((e: unknown) => setApError(errMsg(e, t('neighbors.setup.errAp'))))
      .finally(() => setApBusy(null));
  };

  /** The opened row's "Monitoring setup" panel, or `null` when the row has none. */
  const setupPanel = (n: Neighbor): ReactNode => {
    const key = neighborKey(n);
    const mode = setupMode(n, lookups);
    if (!canConfig || (mode == null && !(key in added))) return null;
    return (
      <SetupPanel
        neighbor={n}
        mode={mode}
        added={key in added ? { name: added[key] } : null}
        peerPath={peerNodePath(peerOf(n, lookups))}
        profiles={profiles}
        creds={creds}
        snmpCreds={snmpCreds}
        probeCredIds={probeCredIds}
        onProbeCredsChange={setProbeCredIds}
        groups={groups}
        destination={destination}
        onDestinationChange={setDestination}
        onShown={markSetupShown}
        setup={setup}
        apBusy={apBusy === key}
        apError={apError}
        onImportAp={(apId) => importAp(key, apId, setupName(n))}
        onMonitor={async (target) => {
          if (await setup.monitor(target)) markAdded(key, target.name ?? null);
        }}
      />
    );
  };
  const openRow = openKey == null ? undefined : neighbors.find((x) => neighborKey(x) === openKey);
  const openSetup =
    openRow != null &&
    canConfig &&
    (setupMode(openRow, lookups) != null || neighborKey(openRow) in added);
  // The address cell's shortcut into the panel: shown only where the panel has something to offer.
  const canSetUp = (n: Neighbor) =>
    canConfig && setupMode(n, lookups) != null && !(neighborKey(n) in added);
  // Where the button would be, why it is not (ADR-179 Inc.9). Only to someone who could press it:
  // to anyone else the answer is the permission, which no button is drawn to say (ADR-056).
  const blockedWhy = (n: Neighbor) =>
    canConfig && !(neighborKey(n) in added) ? setupBlockedReason(n, lookups) : null;

  const specs = neighborFilters(t, lookups);
  const columns: Column<Neighbor>[] = [
    {
      key: 'local',
      header: t('neighbors.colLocalPort'),
      width: '1fr',
      render: (n) => (
        <span className="nd-nb-peerline">
          <span className="mono nd-nb-line" title={n.local_port}>
            {n.local_port}
          </span>
          <SharedMark neighbor={n} lookups={lookups} />
        </span>
      ),
    },
    {
      key: 'peer',
      header: t('neighbors.colPeer'),
      width: '1.6fr',
      render: (n) => <PeerCell neighbor={n} lookups={lookups} />,
    },
    {
      key: 'remote_port',
      header: t('neighbors.colRemotePort'),
      width: '1.1fr',
      render: (n) => (
        <span className="nd-nb-stack">
          <span className="mono nd-nb-line" title={n.remote_port || undefined}>
            {n.remote_port || '—'}
          </span>
          {n.remote_port_desc && (
            <span className="nd-muted nd-nb-sub" title={n.remote_port_desc}>
              {n.remote_port_desc}
            </span>
          )}
        </span>
      ),
    },
    {
      key: 'address',
      header: t('neighbors.colAddress'),
      width: '1.1fr',
      render: (n) => (
        <span className="mono nd-nb-line" title={n.remote_mgmt_addr ?? undefined}>
          {n.remote_mgmt_addr ?? '—'}
        </span>
      ),
    },
    {
      key: 'platform',
      header: t('neighbors.colPlatform'),
      width: '1.4fr',
      render: (n) => <PlatformCell neighbor={n} />,
    },
    {
      key: 'caps',
      sortValue: (n) => neighborCapabilities(n, lookups).caps.join(' ') || null,
      header: t('neighbors.colCapabilities'),
      width: '1fr',
      render: (n) => <Capabilities neighbor={n} lookups={lookups} />,
    },
    {
      key: 'proto',
      header: t('neighbors.colProto'),
      width: '64px',
      render: (n) => (
        <span className="nd-nb-proto" title={t(`neighbors.proto.${n.proto}`)}>
          {t(`neighbors.proto.${n.proto}`)}
        </span>
      ),
    },
    {
      // Where a row is acted on, as on every other list: the button on the rows there is something
      // to set up, and the "is it monitored" filter over all of them (ADR-179 Inc.3). The state
      // itself is the badge beside the neighbour's name.
      key: 'monitoring',
      header: t('neighbors.colMonitoring'),
      width: '150px',
      render: (n) => {
        if (canSetUp(n)) return <SetupButton onOpen={() => setOpenKey(neighborKey(n))} />;
        const why = blockedWhy(n);
        return why ? <SetupBlocked reason={why} /> : null;
      },
    },
  ];
  for (const c of columns) c.filter = specs[c.key];

  // In the URL under `neighbors.` (ADR-153): it survives a reload, and it stays on while the
  // operator walks the tree to the next device — the tab's own "Clear all filters (N)" says why.
  const filtering = useClientFilters(columns, neighbors, { prefix: nodeTabFilterPrefix('neighbors') });
  const { filters, setFilters, counts, anyFiltered } = filtering;
  const sorting = useClientSort(columns, filtering.shown, { prefix: nodeTabFilterPrefix('neighbors') });

  return (
    <div className="nd-nb">
      {error && <p className="form-error nd-tabpad">{error}</p>}

      {reason != null ? (
        <p className="nd-muted nd-tabpad">
          <Trans
            t={t}
            i18nKey={`neighbors.empty.${reason}`}
            components={{ lnk: <ScreenLink to="/settings/system" /> }}
          />
        </p>
      ) : (
        <>
          <div className="nd-nb-summary nd-tabpad">
            <span>{t('neighbors.summary', { count: neighbors.length })}</span>
            {current && (
              <span className="nd-muted">
                {t('neighbors.lastConfirmed', { when: relativeTime(current.last_seen) })}
              </span>
            )}
            {current?.neighbors.truncated && (
              <span className="nd-nb-truncated">{t('neighbors.truncated')}</span>
            )}
            {neighbors.length > 0 && <span className="nd-muted">{t('neighbors.rowHint')}</span>}
          </div>
          <ListToolbar
            list={filtering}
            labels={{
              local: t('neighbors.colLocalPort'),
              peer: t('neighbors.colPeer'),
              remote_port: t('neighbors.colRemotePort'),
              address: t('neighbors.colAddress'),
              monitoring: t('neighbors.colMonitoring'),
              platform: t('neighbors.colPlatform'),
              proto: t('neighbors.colProto'),
            }}
          />
          {/* Taller while an opened row holds a setup panel: at the tab's usual 40vh the panel sat
              in a scroll box a few lines high. */}
          <div
            className={
              openSetup ? 'nd-nb-table nd-nb-table-setup' : 'nd-nb-table'
            }
          >
            <DataTable
              tableId="node.neighbors"
              // An unmonitored address carries a third line, its "Set up monitoring" button
              // (ADR-179 Inc.3); at the fixed 44px it spilled over the next row, which then took
              // its clicks. Rows without one stay the height they were (ADR-078 Inc.5).
              autoRowHeight
              rows={sorting.rows}
              columns={sorting.columns}
              sort={sorting.sort}
              onSortChange={sorting.setSort}
              filters={filters}
              onFiltersChange={setFilters}
              filterCounts={counts}
              rowKey={neighborKey}
              loading={!loaded}
              empty={anyFiltered ? t('common:filter.noMatch') : t('neighbors.empty.none')}
              onRowClick={(n) => {
                const key = neighborKey(n);
                setOpenKey((cur) => (cur === key ? null : key));
              }}
              expanded={(n) =>
                neighborKey(n) === openKey ? (
                  <Details neighbor={n} lookups={lookups} setup={setupPanel(n)} />
                ) : null
              }
              expandedKey={openKey}
              renderCard={(n) => (
                <NeighborCard
                  neighbor={n}
                  lookups={lookups}
                  setup={setupPanel(n)}
                  canSetUp={canSetUp(n)}
                  blockedWhy={blockedWhy(n)}
                />
              )}
            />
          </div>
        </>
      )}

      <History changes={history} loaded={loaded} />
    </div>
  );
}

/** Who the neighbour is: its name — a link when exactly one visible node owns its address — then the
 *  chassis id and the chassis maker underneath (ADR-180). */
function PeerCell({ neighbor: n, lookups }: { neighbor: Neighbor; lookups: NeighborLookups }) {
  const { t } = useTranslation('nodes');
  const peer = peerOf(n, lookups);
  const path = peerNodePath(peer);
  const label = peerLabel(n);
  const secondary = peerSecondary(n, lookups);
  // Whether this device is monitored, beside its name (ADR-179 Inc.3) — matched on the management
  // address, or for a Meraki device that sends none, on the MAC its organization lists (ADR-180
  // Inc.3). No badge where neither matched. What it was matched on is a line in the opened row
  // (ADR-200 Inc.20): the hover sentence it replaced mostly restated the badge.
  const state = neighborAddressState(n, lookups);
  const badge =
    state && state !== 'none' ? (
      <span className={`nd-nb-state ${state}`}>{t(`neighbors.peer.badge.${state}`)}</span>
    ) : null;
  // The same address on other nodes (ADR-180 Inc.4): kept beside the name even when the name
  // picked the peer, because that is what says the address is duplicated. The list is in the
  // opened row as well — a title is hover-only.
  const also = alsoClaimed(peer);
  const alsoMark = also ? (
    <span
      className="nd-nb-dup"
      title={[
        ...also.listed.map(
          (a) => `${a.node_name} — ${t(`neighbors.peer.also.port.${a.port_state}`)}`,
        ),
        ...(also.unlisted > 0 ? [t('neighbors.peer.also.more', { count: also.unlisted })] : []),
      ].join('\n')}
    >
      {t(also.excludesPeer ? 'neighbors.peer.also.chip' : 'neighbors.peer.also.chipAll', {
        count: also.total,
      })}
    </span>
  ) : null;
  return (
    <span className="nd-nb-stack">
      <span className="nd-nb-peerline">
      {path ? (
        <Link
          to={path}
          className="nd-nb-line nd-nb-link"
          title={peer?.node_name ?? label}
          // A link inside a clickable row must not also open or close the row.
          onClick={(e) => e.stopPropagation()}
        >
          {label}
        </Link>
      ) : (
        <span className="nd-nb-line" title={label}>
          {label}
        </span>
      )}
      {badge}
      {alsoMark}
      </span>
      {secondary && (
        <span className="nd-muted nd-nb-sub" title={secondary}>
          {secondary}
        </span>
      )}
    </span>
  );
}

/** "Shared" beside a local port on which the node hears several switches or routers (ADR-043
 *  Inc.5): a hub or a switch that does not speak CDP/LLDP sits in between, so the map draws no
 *  link from it. Pressing it says so. */
function SharedMark({ neighbor: n, lookups }: { neighbor: Neighbor; lookups: NeighborLookups }) {
  const { t } = useTranslation('nodes');
  const peers = sharedPeersOf(n, lookups);
  if (peers == null) return null;
  return (
    // The press must not also open or close the row.
    <span className="nd-nb-shared" onClick={(e) => e.stopPropagation()}>
      <InfoPress
        infoKey="nodes:neighbors.shared.info"
        values={{ count: peers }}
        className="badge badge-warning"
      >
        {t('neighbors.shared.chip')}
      </InfoPress>
    </span>
  );
}

/** Why a "Not monitored" row has no setup button — said where the button would be. */
function SetupBlocked({ reason }: { reason: SetupBlockedReason }) {
  const { t } = useTranslation('nodes');
  const text = t(`neighbors.setup.blocked.${reason}`);
  return (
    <span className="nd-muted nd-nb-setup-why" title={text}>
      {text}
    </span>
  );
}

/** Opens a row's "Monitoring setup" panel. The row's own click toggles the row; this only opens it. */
function SetupButton({ onOpen }: { onOpen: () => void }) {
  const { t } = useTranslation('nodes');
  return (
    <button
      type="button"
      className="nd-nb-setup-open"
      onClick={(e) => {
        e.stopPropagation();
        onOpen();
      }}
    >
      {t('neighbors.setup.open')}
    </button>
  );
}

/** The model / OS: CDP's platform over its version banner, or LLDP's system description. */
function PlatformCell({ neighbor: n }: { neighbor: Neighbor }) {
  const { primary, secondary } = platformCell(n);
  if (!primary) return <span className="nd-muted">—</span>;
  return (
    <span className="nd-nb-stack">
      <span className="nd-nb-line" title={primary}>
        {primary}
      </span>
      {secondary && (
        <span className="nd-muted nd-nb-sub" title={secondary}>
          {secondary}
        </span>
      )}
    </span>
  );
}

/** Everything the neighbour sent, in full and wrapped — what the ellipsized cells above leave out. */
function Details({
  neighbor: n,
  lookups,
  setup,
}: {
  neighbor: Neighbor;
  lookups: NeighborLookups;
  /** The setup panel, drawn above the record when the row has one. */
  setup?: ReactNode;
}) {
  const { t } = useTranslation('nodes');
  const also = alsoClaimed(peerOf(n, lookups));
  const matched = peerMatch(n, lookups);
  return (
    <div className="nd-nb-details">
      {setup}
      {also && <AlsoClaimedList also={also} />}
      <Facts
        layout="rows"
        className="nd-nb-dl"
        items={[
          ...(matched
            ? [
                {
                  key: 'matchedOn',
                  label: t('neighbors.detail.matchedOn'),
                  value: <span className="nd-nb-matched">{t(`neighbors.matchedOn.${matched}`)}</span>,
                },
              ]
            : []),
          ...neighborDetails(n, lookups).map((d) => ({
            key: d.labelKey,
            label: t(`neighbors.detail.${d.labelKey}`),
            value: d.mono ? <span className="mono">{d.value}</span> : d.value,
          })),
        ]}
      />
    </div>
  );
}

/** The other nodes with the peer's address, each linked and with its link state (ADR-180 Inc.4). */
function AlsoClaimedList({ also }: { also: AlsoClaimed }) {
  const { t } = useTranslation('nodes');
  return (
    <div className="nd-nb-also">
      <div className="nd-nb-also-head">{t(also.excludesPeer ? 'neighbors.peer.also.heading' : 'neighbors.peer.also.headingAll', {
          count: also.total,
        })}</div>
      {also.listed.length > 0 && (
        <ul className="nd-nb-also-list">
          {also.listed.map((a) => (
            <li key={a.node_id}>
              <Link
                to={nodeHref(a.node_id)}
                className="nd-nb-link"
                onClick={(e) => e.stopPropagation()}
              >
                {a.node_name}
              </Link>
              <span className={`nd-nb-port ${a.port_state}`}>
                {t(`neighbors.peer.also.port.${a.port_state}`)}
              </span>
            </li>
          ))}
        </ul>
      )}
      {also.unlisted > 0 && (
        <p className="nd-muted nd-nb-note">
          {t('neighbors.peer.also.more', { count: also.unlisted })}
        </p>
      )}
    </div>
  );
}

/** The phone layout: the four facts in reading order, and the full record behind a disclosure —
 *  a phone has no hover to read an ellipsized cell with. */
function NeighborCard({
  neighbor: n,
  lookups,
  setup,
  canSetUp,
  blockedWhy,
}: {
  neighbor: Neighbor;
  lookups: NeighborLookups;
  setup?: ReactNode;
  canSetUp: boolean;
  blockedWhy: SetupBlockedReason | null;
}) {
  const { t } = useTranslation('nodes');
  const [open, setOpen] = useState(false);
  const { primary } = platformCell(n);
  return (
    <div className="nd-nb-card">
      <PeerCell neighbor={n} lookups={lookups} />
      <span className="nd-nb-peerline">
        <span className="mono nd-nb-card-ports">
          {n.local_port} <ArrowRightIcon className="glyph" /> {n.remote_port || '—'}
        </span>
        <SharedMark neighbor={n} lookups={lookups} />
      </span>
      {n.remote_mgmt_addr && <span className="mono nd-nb-line">{n.remote_mgmt_addr}</span>}
      {canSetUp && <SetupButton onOpen={() => setOpen(true)} />}
      {!canSetUp && blockedWhy && <SetupBlocked reason={blockedWhy} />}
      {primary && <span className="nd-nb-card-platform">{primary}</span>}
      <span className="nd-nb-card-chips">
        <Capabilities neighbor={n} lookups={lookups} />
        <span className="nd-nb-proto">{t(`neighbors.proto.${n.proto}`)}</span>
      </span>
      <button
        type="button"
        className="nd-nb-card-toggle"
        aria-expanded={open}
        onClick={(e) => {
          e.stopPropagation();
          setOpen((v) => !v);
        }}
      >
        {open ? t('neighbors.detail.hide') : t('neighbors.detail.show')}
      </button>
      {open && <Details neighbor={n} lookups={lookups} setup={setup} />}
    </div>
  );
}

/** "Monitoring setup" for one unmonitored neighbour (ADR-179 Inc.3 decision 2): the way its manager
 *  adds it, or Discovery's Detect → Monitor cell over the same `useEndpointSetup` state. */
function SetupPanel({
  neighbor: n,
  mode,
  added,
  peerPath,
  profiles,
  creds,
  snmpCreds,
  probeCredIds,
  onProbeCredsChange,
  groups,
  destination,
  onDestinationChange,
  onShown,
  setup,
  apBusy,
  apError,
  onImportAp,
  onMonitor,
}: {
  neighbor: Neighbor;
  mode: NeighborSetupMode | null;
  /** Added from here in this visit, under this name. */
  added: { name: string | null } | null;
  /** The node the address now belongs to, once the list has been read again. */
  peerPath: string | null;
  profiles: ProfileSummary[];
  creds: CredentialSummary[];
  snmpCreds: CredentialSummary[];
  probeCredIds: string[];
  onProbeCredsChange: (ids: string[]) => void;
  groups: NodeGroup[];
  destination: SetupDestination;
  onDestinationChange: (next: SetupDestination) => void;
  /** Called once drawn, so the tab reads the profiles and credentials this panel picks from —
   *  whichever row, card button or disclosure drew it (ADR-179 Inc.7 decision 3). */
  onShown: () => void;
  setup: ReturnType<typeof useEndpointSetup>;
  apBusy: boolean;
  apError: string | null;
  onImportAp: (apId: string) => void;
  onMonitor: (target: SetupTarget) => Promise<void>;
}) {
  const { t } = useTranslation('nodes');
  const { t: tm } = useTranslation('monitoring');
  useEffect(() => {
    onShown();
  }, [onShown]);
  const head = <SectionHead title={t('neighbors.setup.title')} />;

  if (added) {
    return (
      <section className="nd-nb-setup" onClick={(e) => e.stopPropagation()}>
        {head}
        <p className="nd-nb-setup-done">
          <CheckIcon className="glyph" />{' '}
          {added.name
            ? t('neighbors.setup.done', { name: added.name })
            : t('neighbors.setup.doneBare')}{' '}
          {peerPath && (
            <Link to={peerPath} className="nd-nb-link">
              {t('neighbors.setup.openNode')} <ArrowRightIcon className="glyph" />
            </Link>
          )}
        </p>
      </section>
    );
  }
  if (mode == null) return null;

  let body: ReactNode;
  switch (mode.kind) {
    case 'controller':
      body = mode.imported ? (
        <p className="nd-muted">
          {t('neighbors.setup.controllerImported', { controller: mode.controllerName })}
        </p>
      ) : (
        <>
          <p className="nd-muted">{t('neighbors.setup.controller', { controller: mode.controllerName })}</p>
          <div>
            <Button variant="primary" disabled={apBusy} onClick={() => onImportAp(mode.apId)}>
              {t('neighbors.setup.addFromController', { controller: mode.controllerName })}
            </Button>
          </div>
          {apError && <p className="form-error">{apError}</p>}
        </>
      );
      break;
    case 'meraki':
      body = (
        <>
          <p className="nd-muted">{t('neighbors.setup.meraki', { org: mode.orgName })}</p>
          <Link to={merakiOrgPath(mode.orgId)} className="nd-nb-link">
            {t('neighbors.setup.openOrg', { org: mode.orgName })} <ArrowRightIcon className="glyph" />
          </Link>
        </>
      );
      break;
    case 'standalone_ap':
    case 'device': {
      const ap = mode.kind === 'standalone_ap';
      const target: SetupTarget = {
        id: mode.discoveryId,
        ip: n.remote_mgmt_addr ?? '',
        name: setupName(n),
      };
      body = (
        <>
          {ap && <p className="nd-muted">{t('neighbors.setup.apHint')}</p>}
          <Fields className="nd-nb-setup-fields">
            {/* A group: the picker is a list of checkboxes with their own labels. */}
            <FieldGroup
              label={tm('discovery.credsLabel')}
              infoKey="nodes:neighbors.setup.credsOrder.info"
            >
              <CredentialPicker options={snmpCreds} selected={probeCredIds} onChange={onProbeCredsChange} />
              <Link className="field-link" to="/nodes/credentials">
                {tm('discovery.manageCreds')} <ArrowRightIcon className="glyph" />
              </Link>
            </FieldGroup>
            <EndpointDestination
              groups={groups}
              value={destination}
              onChange={onDestinationChange}
              offerFilingByRange={setup.offerFilingByRange}
            />
          </Fields>
          <EndpointSetupCell
            target={target}
            setup={setup}
            profiles={profiles}
            creds={creds}
            probeCredCount={probeCredIds.length}
            onMonitor={() => void onMonitor(target)}
            noAnswer={
              ap ? (
                <span>
                  <Trans
                    t={t}
                    i18nKey="neighbors.setup.apNoAnswer"
                    components={{
                      ctl: <Link to="/nodes" />,
                      mer: <Link to="/settings/integrations/meraki" />,
                    }}
                  />
                </span>
              ) : undefined
            }
          />
          {setup.error && <p className="form-error">{setup.error}</p>}
        </>
      );
      break;
    }
    default: {
      const never: never = mode;
      return never;
    }
  }
  return (
    // Controls inside an opened row must not also close it.
    <section className="nd-nb-setup" onClick={(e) => e.stopPropagation()}>
      {head}
      {body}
    </section>
  );
}

/** The peer's advertised roles, as chips. Rendered from the tokens the backend normalized both
 *  protocols onto, so there is no per-protocol legend to keep in sync. Also drawn by the Interfaces
 *  list's neighbour popover (ADR-145), so the two surfaces cannot name a role differently. */
export function Capabilities({
  neighbor,
  lookups,
}: {
  neighbor: Neighbor;
  /** When given, a row that advertised none shows what its Meraki device listing says it is. */
  lookups?: NeighborLookups;
}) {
  const { t } = useTranslation('nodes');
  const { caps, fromListing } = neighborCapabilities(neighbor, lookups);
  if (caps.length === 0) return <span className="nd-muted">—</span>;
  return (
    <span
      className="nd-nb-caps"
      title={fromListing ? t('neighbors.capabilityFromListing') : undefined}
    >
      {caps.map((c) => (
        <span key={c} className="nd-nb-cap">
          {t(`neighbors.capability.${c}`, { defaultValue: c })}
        </span>
      ))}
    </span>
  );
}

/** The append-on-change timeline. Each entry says what moved relative to the observation before it;
 *  the oldest recorded entry has no predecessor, so every link in it reads as new. */
function History({ changes, loaded }: { changes: NeighborChange[]; loaded: boolean }) {
  const { t } = useTranslation('nodes');
  if (!loaded) return null;
  return (
    <Stack as="section" gap={8} className="nd-nb-history nd-tabpad">
      <SectionHead title={t('neighbors.historyTitle')} />
      {changes.length === 0 ? (
        <p className="nd-muted">{t('neighbors.historyEmpty')}</p>
      ) : (
        <ol className="nd-nb-timeline">
          {changes.map((c, i) => {
            // The page is newest-first, so the observation *before* this one is the next element.
            // The last element on the page has no predecessor here — for the genesis row that is
            // genuinely true, and otherwise it just means the previous change is on the next page,
            // where showing every link as new is the honest reading of what we loaded.
            const previous = changes[i + 1]?.neighbors ?? null;
            const rows = diffNeighbors(previous, c.neighbors);
            const diff = (
              <ul className="nd-nb-diff">
                {rows.map((r) => (
                  <DiffLine key={`${r.kind}-${neighborKey(r.neighbor)}`} row={r} />
                ))}
                {rows.length === 0 && (
                  <li className="nd-muted">{t('neighbors.diff.unchangedDetail')}</li>
                )}
              </ul>
            );
            return (
              <li key={c.id} className="nd-nb-entry">
                <div className="nd-nb-when" title={c.at}>
                  {relativeTime(c.at)}
                </div>
                {c.format_changed ? (
                  // ADR-182: the collector respelled its rows, so every port reads as unplugged
                  // and plugged back in. Say so first, and keep that list folded — a real change
                  // read at the same moment is still in it for whoever opens it.
                  <div className="nd-nb-respelled">
                    <p className="nd-nb-respelled-note">{t('neighbors.respelled.note')}</p>
                    <details>
                      <summary>{t('neighbors.respelled.show', { lines: rows.length })}</summary>
                      {diff}
                    </details>
                  </div>
                ) : (
                  diff
                )}
              </li>
            );
          })}
        </ol>
      )}
    </Stack>
  );
}

function DiffLine({ row }: { row: NeighborDiffRow }) {
  const { t } = useTranslation('nodes');
  return (
    <li className={`nd-nb-diffline ${row.kind}`}>
      <span className="nd-nb-diffkind">{t(`neighbors.diff.${row.kind}`)}</span>
      <span className="mono">{row.neighbor.local_port}</span>
      <span className="nd-muted">
        <ArrowRightIcon className="glyph" />
      </span>
      <span>{peerLabel(row.neighbor)}</span>
      {row.neighbor.remote_port && <span className="mono">{row.neighbor.remote_port}</span>}
    </li>
  );
}
