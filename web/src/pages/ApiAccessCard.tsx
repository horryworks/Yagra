// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ API / MCP ▸ API access (ADR-044 Inc.4): HTTPS only, or plain HTTP beside it. Choosing the
// other one asks first, because core restarts and closing the port cuts off whoever still uses it.

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { api } from '../services/api';
import type { ApiPortSettings } from '../types/api';
import { Card } from '../components/ui/Card';
import { Facts } from '../components/ui/Facts';
import { ChoiceGroup, Fields } from '../components/ui/FormLayout';
import { FormError, FormFooter } from '../components/ui/FormFooter';
import { Modal } from '../components/ui/Modal';
import { Callout } from '../components/ui/Section';
import { done } from '../lib/submitState';
import { useSubmit } from '../lib/useSubmit';
import {
  API_ACCESS_MODES,
  apiAccessMode,
  apiAccessOutcome,
  apiUrls,
  type ApiAccessMode,
} from './apiAccess';

/** How often, and for how long, the card re-reads the port after asking for a change. */
const CHANGE_POLL_MS = 3_000;
const CHANGE_WAIT_MS = 5 * 60_000;

function ConfirmModal({
  wanted,
  httpUrl,
  onClose,
  onAccepted,
}: {
  wanted: ApiAccessMode;
  httpUrl: string;
  onClose: () => void;
  onAccepted: (runId: string) => void;
}) {
  const { t } = useTranslation('settings-tokens');
  const form = useSubmit({ errorFallback: t('apiAccess.failed'), onDone: onAccepted });
  const go = () =>
    form.submit(() => api.setApiPort(wanted === 'both').then((accepted) => done(accepted.id)));
  return (
    <Modal
      title={t(`apiAccess.confirm.${wanted}.title`)}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={go}
          submitLabel={t(`apiAccess.confirm.${wanted}.submit`)}
          variant={wanted === 'https' ? 'danger' : 'primary'}
        />
      }
    >
      <Fields>
        <Callout tone="warning">{t(`apiAccess.confirm.${wanted}.effect`, { url: httpUrl })}</Callout>
        <p className="modal-confirm-text">{t('apiAccess.confirm.restart')}</p>
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

export function ApiAccessCard() {
  const { t } = useTranslation('settings-tokens');
  const [settings, setSettings] = useState<ApiPortSettings | null>(null);
  const [asking, setAsking] = useState<ApiAccessMode | null>(null);
  const [change, setChange] = useState<{ wanted: ApiAccessMode; runId: string } | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let live = true;
    api
      .getApiPort()
      .then((s) => live && setSettings(s))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, []);

  // Core restarts under this page, so a read that fails here is expected and says nothing. The wait
  // is bounded: a change that never lands leaves the card on the state the port is really in.
  useEffect(() => {
    if (!change) return;
    let live = true;
    const until = Date.now() + CHANGE_WAIT_MS;
    const timer = setInterval(() => {
      Promise.all([api.getApiPort(), api.getUpgradeStatus()])
        .then(([s, u]) => {
          if (!live) return;
          setSettings(s);
          const outcome = apiAccessOutcome(change.wanted, change.runId, s, u.last_run);
          if (outcome === 'waiting') return;
          setFailed(outcome === 'failed');
          setChange(null);
        })
        .catch(() => undefined);
      if (Date.now() > until) {
        setFailed(true);
        setChange(null);
      }
    }, CHANGE_POLL_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [change]);

  if (!settings) return null;

  const urls = apiUrls(window.location, settings.port);
  const detail: Record<ApiAccessMode, string> = {
    https: urls.https,
    both: `${urls.https}, ${urls.http}`,
  };
  const mode = apiAccessMode(settings);

  return (
    <Card title={t('apiAccess.heading')}>
      {settings.can_switch || change ? (
        <ChoiceGroup
          name="api-access"
          label={t('apiAccess.heading')}
          value={change?.wanted ?? mode}
          onChange={(next) => {
            setFailed(false);
            setAsking(next);
          }}
          options={API_ACCESS_MODES.map((m) => ({
            value: m,
            label: t(`apiAccess.mode.${m}`),
            detail: <span className="mono">{detail[m]}</span>,
            disabled: change !== null,
          }))}
        />
      ) : (
        <Facts
          items={[
            {
              label: t(`apiAccess.mode.${mode}`),
              value: <span className="mono">{detail[mode]}</span>,
            },
          ]}
        />
      )}
      {change && (
        <p className="form-status" role="status">
          {t('apiAccess.restarting')}
        </p>
      )}
      {failed && (
        <Callout tone="critical" live>
          {t('apiAccess.failed')}
        </Callout>
      )}
      {asking && (
        <ConfirmModal
          wanted={asking}
          httpUrl={urls.http}
          onClose={() => setAsking(null)}
          onAccepted={(runId) => {
            setChange({ wanted: asking, runId });
            setAsking(null);
          }}
        />
      )}
    </Card>
  );
}
