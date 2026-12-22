// SPDX-License-Identifier: AGPL-3.0-only
// The one control that picks an existing poller pool (ADR-107 Inc.6).
//
// It was a text box in five dialogs. A mistyped name was accepted and became a pool nothing polls,
// so the node silently stopped being monitored — and the browser offered its own autofill history
// over it. A new pool is created on Settings > Pollers; everywhere else picks one that exists.
//
// It draws the whole `Field`, not just the `<select>`, because a failed read has to be said: a list
// holding only the inherit option would otherwise read as "there are no pools".

import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { poolSelectOptions } from '../../lib/pool';
import { useLoad } from '../../lib/useLoad';
import { api } from '../../services/api';
import type { PoolOption } from '../../types/api';
import { Field, Select } from './Field';

export function PoolField({
  label,
  value,
  onChange,
  emptyOption,
  autoFocus,
}: {
  label: ReactNode;
  /** The chosen pool; `''` ⇒ none of its own. */
  value: string;
  onChange: (pool: string) => void;
  /** What `''` means here: the inherited pool, or "All pools". */
  emptyOption: string;
  autoFocus?: boolean;
}) {
  const { t } = useTranslation('nodes');
  const { data, error } = useLoad<PoolOption[] | null>(
    () => api.listPools().then((r) => r.pools),
    [],
    { initial: null, errorFallback: t('err.loadPools') },
  );
  return (
    <Field label={label} error={error}>
      <Select value={value} onChange={(e) => onChange(e.target.value)} autoFocus={autoFocus}>
        <option value="">{emptyOption}</option>
        {poolSelectOptions(data, value).map((p) => (
          <option key={p.name} value={p.name}>
            {p.unserved ? t('field.poolUnserved', { pool: p.name }) : p.name}
          </option>
        ))}
      </Select>
    </Field>
  );
}
