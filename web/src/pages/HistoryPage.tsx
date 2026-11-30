// SPDX-License-Identifier: AGPL-3.0-only
// Alert history (Alerts ▸ History). Append-only lifecycle log from /alerts/history. Each row
// is a transition (fire / clear / grouped into an outage, ADR-270), and opens to show the outage it
// was grouped into, the nodes an outage held and what it sent. Since ADR-270 the delivery log is
// this screen's second view, for those who may read it. MTTR is open→clear in this model (§3.2: ack/response time is
// external and not measured here). Empty in skeleton mode (no persistent store). Rendered with
// the virtualized DataTable on the v2 table standard. The log itself is
// `components/AlertHistory/AlertHistoryLog.tsx`, which a node's Alerts tab draws too (ADR-275).

import { useSearchParams } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { Page } from '../components/ui/Page';
import { PageHeader } from '../components/ui/PageHeader';
import { Tabs } from '../components/ui/Tabs';
import { useCan } from '../store';
import { readEnumParam, writeEnumParam } from '../lib/filterParams';
import { AlertHistoryLog } from '../components/AlertHistory/AlertHistoryLog';
import { DeliveryLogView } from './DeliveryLog';
import { HISTORY_VIEW_KEY, HISTORY_VIEWS, type HistoryView } from './historyRow';

export function HistoryPage() {
  const { t } = useTranslation('alerts');
  const [params, setParams] = useSearchParams();
  // The delivery log names where pages went, so it is read with ManageSystem (ADR-195); without it
  // the screen is the transitions alone, whatever the URL asks.
  const canDeliveries = useCan('manage_system');
  const asked = readEnumParam(params, HISTORY_VIEW_KEY, HISTORY_VIEWS, 'transitions');
  const view: HistoryView = canDeliveries ? asked : 'transitions';
  // One write, and only the view: each view's filters are its own, so they do not cross over.
  const onView = (next: HistoryView) => {
    const p = new URLSearchParams();
    writeEnumParam(p, HISTORY_VIEW_KEY, next, 'transitions');
    setParams(p);
  };
  return (
    <Page layout="list">
      <PageHeader
        title={t('nav:alerts.history')}
        trail={[{ label: t('nav:sections.alerts') }, { label: t('nav:alerts.history') }]}
      />
      {canDeliveries && (
        <Tabs
          tabs={HISTORY_VIEWS.map((v) => ({ key: v, label: t(`history.views.${v}`) }))}
          active={view}
          onChange={onView}
        />
      )}
      {view === 'deliveries' ? <DeliveryLogView /> : <AlertHistoryLog />}
    </Page>
  );
}
