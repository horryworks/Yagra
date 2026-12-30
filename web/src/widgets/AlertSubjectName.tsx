// SPDX-License-Identifier: AGPL-3.0-only
// What an alert is about, rendered. One component because the branch had been written out three
// times — the triage rows, the history table and the flapping-watchlist widget — and the third copy
// was wrong, in the way `extensibility.md` predicts: the copies nobody reads during an incident are
// the copies that rot.
//
// The fault it removes is not cosmetic. An alert's `node` field is a node's UUID **or**
// `pool:<name>` (see `lib/alertSubject`), and the widget read it without asking which. That put
// `pool:tokyo` on screen styled as an unresolvable reference — a poller-pool outage reading as a
// broken row — and fed the same string to the node-name resolver, where it fails to parse as a UUID
// and takes the entire batch's other ids down with it.

import type { HasSubject } from '../lib/alertSubject';
import { alertSubject } from '../lib/alertSubject';
import { useTranslation } from 'react-i18next';
import { DrillLink } from '../components/ui/DrillLink';
import { EntityName } from '../components/ui/EntityName';
import { InfoPress, InfoTip } from '../components/ui/InfoTip';
import { cloudOrgPathById, merakiOrgPath, nodeHref } from '../lib/entityHref';
import { GIT_REMOTE_PATH } from '../pages/integrations/gitRemote';
import './AlertSubjectName.css';

/** Renders the alert's subject: a node's resolved name (UUID on hover), or the poller pool the
 *  alert is about. `nodeName` is the caller's `useEntityNames()` resolver, threaded in so the
 *  visible window still batches into one request. */
export function AlertSubjectName({
  alert,
  nodeName,
}: {
  alert: HasSubject;
  nodeName: (id: string) => string;
}) {
  const { t } = useTranslation('alerts');
  const subject = alertSubject(alert);
  // A switch with a `never` default: the two-way `if` this replaced labelled every non-node
  // subject "Poller pool", and a third kind would have compiled straight into that sentence.
  switch (subject.kind) {
    case 'node':
      // The name opens the node (ADR-209 decision 2): "which device, and what else is wrong with
      // it" is the first question a row raises, and it used to mean finding the node again by hand.
      return (
        <EntityName
          name={nodeName(subject.nodeId)}
          id={subject.nodeId}
          to={nodeHref(subject.nodeId)}
        />
      );
    case 'pool':
      // A pool name is already the human-readable thing — there is no inventory row to resolve
      // it through, and the label is what tells an operator this row is about Yagra's own polling
      // rather than about a device.
      // Pressed rather than hovered (ADR-200): what makes a pool a subject is the one thing on the
      // row an operator may not know, and a hover title never reaches a touch screen.
      return (
        <InfoPress infoKey="alerts:row.poolSubjectWhy.info">
          {t('row.poolSubject', { pool: subject.name })}
        </InfoPress>
      );
    case 'meraki_org':
    case 'cloud_org': {
      // One alert for the whole organization (ADR-164 decision 18): its devices did not fail, the API
      // that reports on them did. The link goes to the page that says which collect is failing
      // and why — the organization is identified by id, and an id is not what anyone reads.
      // The name stays a link, so the explanation is an ⓘ beside it rather than the name itself:
      // a link cannot also be the button that opens a popover.
      // The visible name doubles as the link's `title`, for when a narrow column cuts it.
      const named = { org: subject.name ?? subject.orgId };
      const cloud = subject.kind === 'cloud_org';
      const label = cloud ? t('row.cloudOrgSubject', named) : t('row.merakiOrgSubject', named);
      return (
        <span className="alert-subject-org">
          <DrillLink
            to={cloud ? cloudOrgPathById(subject.orgId) : merakiOrgPath(subject.orgId)}
            title={label}
          >
            {label}
          </DrillLink>
          <InfoTip infoKey="alerts:row.orgSubjectWhy.info" label={label} />
        </span>
      );
    }
    case 'config_remote':
      // One destination for the deployment (ADR-210 stage 4): the link is the page that says why
      // the last push failed.
      return <DrillLink to={GIT_REMOTE_PATH}>{t('row.configRemoteSubject')}</DrillLink>;
    default: {
      const unknown: never = subject;
      return unknown;
    }
  }
}
