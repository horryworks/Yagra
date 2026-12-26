// SPDX-License-Identifier: AGPL-3.0-only
// The top bar's one word that a newer WebUI is being served, and the way to it (ADR-290). Drawn
// only while there is one. The phone's bar has room for the mark alone.

import { useTranslation } from 'react-i18next';
import { useNewBuild } from '../../hooks/useNewBuild';
import { reloadOnRequest } from '../../lib/buildReload';
import { Button } from '../ui/Button';
import { ReloadIcon } from '../ui/icons';

export function NewBuildButton({ compact = false }: { compact?: boolean }) {
  const { t } = useTranslation('nav');
  if (!useNewBuild()) return null;
  const load = () => void reloadOnRequest();
  const size = compact ? 18 : 14;
  const mark = <ReloadIcon width={size} height={size} />;
  if (compact) {
    return (
      <button type="button" className="mtopbar-bell" onClick={load} aria-label={t('shell.loadNewVersion')}>
        {mark}
      </button>
    );
  }
  return (
    <Button type="button" variant="primary" onClick={load}>
      {mark} {t('shell.loadNewVersion')}
    </Button>
  );
}
