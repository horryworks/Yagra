// SPDX-License-Identifier: AGPL-3.0-only
// The logins of NodeDetail ▸ Config (ADR-242 decision 10): how each one ended over SSH and over
// telnet, and one row of the log of every try. What a cell says is `configBackupForm.ts`'s.

import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { formatExactTime } from '../../lib/format';
import type { AttemptView, ConfigBackupView } from '../../types/api';
import { attemptMark, protocolMark, protocolsTried } from './configBackupForm';
import './ConfigLogins.css';

/** One row per login in the order tried, one column per protocol this node may be reached over. */
export function LoginResults({ view, nameOf }: { view: ConfigBackupView; nameOf: (id: string) => string }) {
  const { t } = useTranslation('nodes');
  const protocols = protocolsTried(view.input);
  return (
    <div className={`cfgl-grid cfgl-of-${protocols.length}`} role="table" aria-label={t('config.settings.results')}>
      <div role="row" className="cfgl-row cfgl-head">
        <span role="columnheader">{t('config.settings.login')}</span>
        {protocols.map((p) => (
          <span key={p} role="columnheader">
            {t(`config.protocol.${p}`)}
          </span>
        ))}
      </div>
      {view.candidates.map((id, i) => (
        <div key={id} role="row" className="cfgl-row">
          <span role="cell" className="cfgl-name">{`${i + 1}. ${nameOf(id)}`}</span>
          {protocols.map((p) => {
            const mark = protocolMark(view, id, p);
            return (
              <span key={p} role="cell" className={`cfgb-tone-${mark.tone}`}>
                {t(mark.key)}
              </span>
            );
          })}
        </div>
      ))}
    </div>
  );
}

/** One login attempt in the history: when, which login, over what, and how it ended. */
export function AttemptRow({ attempt, login }: { attempt: AttemptView; login: string }): ReactNode {
  const { t } = useTranslation('nodes');
  const mark = attemptMark(attempt);
  const dot = mark.tone === 'ok' ? 'save' : mark.tone === 'bad' ? 'fail' : 'quiet';
  return (
    <li className="cfgb-h-row cfgl-try">
      <span className="cfgb-h-at">{formatExactTime(attempt.at)}</span>
      <span className={`cfgb-h-mark cfgb-h-${dot}`} aria-hidden="true" />
      <span className="cfgb-h-what">{login}</span>
      <span className="cfgl-proto">{attempt.input && t(`config.protocol.${attempt.input}`)}</span>
      <span className={`cfgb-tone-${mark.tone}`}>{t(mark.key)}</span>
    </li>
  );
}
