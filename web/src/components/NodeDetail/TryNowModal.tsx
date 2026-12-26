// SPDX-License-Identifier: AGPL-3.0-only
// "Try now" (ADR-240 decision 18): sends devices still looking for a login on past the limit they
// share. Asked first, because that limit is what keeps a shared account from being locked. Opened
// from the Config tab for one device and from Nodes ▸ Config backups for many.

import { useTranslation } from 'react-i18next';
import { api } from '../../services/api';
import { ConfirmDeleteModal } from '../ui/ConfirmDeleteModal';

export interface TryNowAsk {
  ids: string[];
  /** The login they try next, when they all try the same one and its name can be shown. */
  login: string | null;
}

export function TryNowModal({
  ask,
  after,
  onClose,
  onDone,
}: {
  ask: TryNowAsk;
  /** Runs once the devices are sent on, before the dialog closes. */
  after?: () => Promise<unknown>;
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('nodes');
  const count = ask.ids.length;
  return (
    <ConfirmDeleteModal
      title={t('config.tryNow.title', { count, login: ask.login ?? t('config.tryNow.nextLogin') })}
      confirmLabel={t('config.tryNow.submit', { count })}
      errorFallback={t('config.err.tryNow')}
      onConfirm={() => api.tryConfigLogins({ node_ids: ask.ids }).then(() => after?.())}
      onClose={onClose}
      onDone={onDone}
    >
      {t('config.tryNow.warning')}
    </ConfirmDeleteModal>
  );
}
