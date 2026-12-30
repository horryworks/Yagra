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
import type { HostLocation, HostPort } from '../../types/api';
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
  const [showAll, setShowAll] = useState(false);

  useEffect(() => {
    setShowAll(false);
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
  const { host } = line;
  const more = host.other_ports_total;
  return (
    <div className="host-line" role="status">
      <span className="host-line-id">
        {host.ips[0] && <span>{asked === 'ip' ? term.trim() : host.ips[0]}</span>}
        <span>{host.mac}</span>
      </span>
      {line.kind === 'noPort' ? <span>{t('host.noPort')}</span> : <PortText port={line.port} />}
      {more > 0 && (
        <Button variant="ghost" aria-expanded={showAll} onClick={() => setShowAll((v) => !v)}>
          {t('host.more', { count: more })}
        </Button>
      )}
      {showAll && host.other_ports.map((p) => <PortText key={interfaceScopeId(p.node_id, p.ifindex)} port={p} />)}
    </div>
  );
}
