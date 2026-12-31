// SPDX-License-Identifier: AGPL-3.0-only
// Where the address in the inventory search box is plugged in (ADR-303): one line above the tree,
// the switch and port linked to that port. Draws nothing unless the term is a whole address.

import { useEffect, useState } from 'react';
import { Link } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { interfaceDrill } from '../../dashboard/widgets/drill';
import { relativeTime } from '../../lib/format';
import { hostAddressKind, hostLine } from '../../lib/hostSearch';
import { interfaceScopeId } from '../../lib/interfaceScope';
import { api } from '../../services/api';
import type { HostLocation, HostPort, LocatedHost } from '../../types/api';
import { Button } from '../ui/Button';
import { ScreenLink } from '../ui/ScreenLink';
import './HostLocationLine.css';

/** One port: its switch and name as a link, then what tells it from the next. */
function PortText({ port }: { port: HostPort }) {
  const { t } = useTranslation('nodes');
  return (
    <span className="host-line-port">
      <Link className="screen-link" to={interfaceDrill(port.node_id, port.ifindex)}>
        {port.node_name} {port.if_name ?? t('host.ifindex', { n: port.ifindex })}
      </Link>
      {port.vlans.length > 0 && <span>VLAN {port.vlans.join(', ')}</span>}
      {port.uplink && <span>{t('host.uplink')}</span>}
      <span>{relativeTime(port.seen_at)}</span>
    </span>
  );
}

/** One host: its addresses, where it is, and the other ports that have it when asked. */
function HostText({ host, port, ip }: { host: LocatedHost; port: HostPort | null; ip?: string }) {
  const { t } = useTranslation('nodes');
  const [showAll, setShowAll] = useState(false);
  const listed = host.other_ports.length;
  const total = host.other_ports_total;
  return (
    <>
      <span className="host-line-id mono">
        {(ip ?? host.ips[0]) && <span>{ip ?? host.ips[0]}</span>}
        <span>{host.mac}</span>
      </span>
      {port ? <PortText port={port} /> : <span>{t('host.noPort')}</span>}
      {total > 0 && (
        <Button variant="ghost" aria-expanded={showAll} onClick={() => setShowAll((v) => !v)}>
          {t('host.more', { count: total })}
        </Button>
      )}
      {showAll &&
        host.other_ports.map((p) => (
          <PortText key={interfaceScopeId(p.node_id, p.ifindex)} port={p} />
        ))}
      {showAll && listed < total && <span>{t('host.first', { shown: listed, total })}</span>}
    </>
  );
}

export function HostLocationLine({
  term,
  treeHasMatches,
}: {
  /** The settled search term. */
  term: string;
  /** The tree answers this term itself. `null` while it is not known yet. */
  treeHasMatches: boolean | null;
}) {
  const { t } = useTranslation('nodes');
  const asked = hostAddressKind(term);
  const [answer, setAnswer] = useState<{ term: string; found: HostLocation | null } | null>(null);

  useEffect(() => {
    if (!asked) return undefined;
    let cancelled = false;
    api
      .locateHost(term)
      .then((found) => !cancelled && setAnswer({ term, found }))
      .catch(() => !cancelled && setAnswer({ term, found: null }));
    return () => {
      cancelled = true;
    };
  }, [term, asked]);

  if (!asked || answer?.term !== term || treeHasMatches === null) return null;
  if (!answer.found) {
    return (
      <div className="host-line" role="alert">
        {t('host.failed')}
      </div>
    );
  }
  const line = hostLine(answer.found, asked, treeHasMatches);
  if (!line) return null;
  if (line.kind === 'notRead' || line.kind === 'partial' || line.kind === 'notFound') {
    return (
      <div className="host-line" role="status">
        <span>{t(`host.${line.kind}`)}</span>
        {line.kind === 'notRead' && <ScreenLink to="/settings/system" />}
      </div>
    );
  }
  const ip = asked === 'ip' ? term.trim() : undefined;
  return (
    <div className="host-line" role="status">
      {line.kind === 'noPort' ? (
        <HostText key={term} host={line.host} port={null} ip={ip} />
      ) : (
        line.hosts.map(({ host, port }) => (
          <HostText key={`${term} ${host.mac}`} host={host} port={port} ip={ip} />
        ))
      )}
    </div>
  );
}
