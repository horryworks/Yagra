// SPDX-License-Identifier: AGPL-3.0-only
// How Nodes ▸ Config backups narrows to the devices about to be switched (ADR-224 decision 13): by
// name, by folder and by model. The folder is matched on its whole path, so typing a site's name
// keeps every device under it. Client-side: the whole list arrives in one read.

import type { TFunction } from 'i18next';
import { TEXT_MODES, type ColumnFilterSpec } from '../lib/columnFilter';
import type { ConfigBackupRow } from '../types/api';
import { AUTO_SAVE_FILTERS, autoSaveStanding } from './configAutoSave';

/** The URL's word for "no model". No model Yagra offers is spelled this way. */
export const NO_MODEL = '-';

export function configBackupFilters(
  t: TFunction,
  models: readonly string[],
  folderOf: (row: ConfigBackupRow) => string,
): Record<string, ColumnFilterSpec<ConfigBackupRow>> {
  return {
    node: {
      kind: 'text',
      modes: TEXT_MODES,
      not: true,
      readText: (r) => [r.name],
      containsSemantics: 'substring',
      placeholder: t('config.list.cols.node'),
    },
    folder: {
      kind: 'text',
      modes: TEXT_MODES,
      not: true,
      readText: (r) => [folderOf(r)],
      containsSemantics: 'substring',
      placeholder: t('config.list.cols.folder'),
    },
    model: {
      kind: 'enum',
      options: [
        ...models.map((m) => ({ value: m, label: m })),
        { value: NO_MODEL, label: t('config.settings.noModel') },
      ],
      readValue: (r) => r.model ?? NO_MODEL,
      allLabel: t('config.list.state.all'),
      counts: 'client',
    },
    autoSave: {
      kind: 'enum',
      options: AUTO_SAVE_FILTERS.map((k) => ({ value: k, label: t(`config.autoSave.is.${k}`) })),
      readValue: (r) => autoSaveStanding(r)?.kind,
      allLabel: t('config.list.state.all'),
      counts: 'client',
    },
  };
}

/** The models the list holds, for the filter's options. */
export function modelsIn(rows: readonly ConfigBackupRow[]): string[] {
  return [...new Set(rows.flatMap((r) => (r.model ? [r.model] : [])))].sort();
}
