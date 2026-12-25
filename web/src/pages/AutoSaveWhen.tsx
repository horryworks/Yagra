// SPDX-License-Identifier: AGPL-3.0-only
// When the save a confirm is about to ask for goes out, and with which login (ADR-224 Inc.4 decision
// 29). Shared by Nodes ▸ Config backups and the node's Config tab. Drawn inside the dialog's one
// paragraph, so its lines are spans.

import { useTranslation } from 'react-i18next';
import type { SavePlan } from './configAutoSave';

export function AutoSaveWhen({ plan, names }: { plan: SavePlan; names: ReadonlyMap<string, string> }) {
  const { t } = useTranslation('nodes');
  const now = plan.now.reduce((n, l) => n + l.count, 0);
  const total = now + plan.noLogin + plan.noPoller;
  // Named only when every login can be: a caller who may not read credentials gets the count.
  const named = plan.now.map((l) => {
    const name = l.credential_id ? names.get(l.credential_id) : undefined;
    return name && total > 1 ? `${name} (${l.count})` : name;
  });
  const lines = [
    now > 0 &&
      (named.every(Boolean)
        ? t('config.autoSave.now', { logins: named.join(', ') })
        : t('config.autoSave.nowCount', { count: now })),
    plan.noLogin > 0 &&
      (total === 1 ? t('config.autoSave.noLogin') : t('config.autoSave.noLoginCount', { count: plan.noLogin })),
    plan.noPoller > 0 && t('config.autoSave.noPollerCount', { count: plan.noPoller }),
  ].filter((l): l is string => typeof l === 'string');
  return (
    <>
      {lines.map((l) => (
        <span key={l}>
          {l}
          <br />
        </span>
      ))}
    </>
  );
}
