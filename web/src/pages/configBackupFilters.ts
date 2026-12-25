// SPDX-License-Identifier: AGPL-3.0-only
// How Nodes ▸ Config backups narrows to the devices about to be switched (ADR-224 decision 13): by
// name, by folder and by model. The folder is matched on its whole path, so typing a site's name
// keeps every device under it. Client-side: the whole list arrives in one read.

import type { TFunction } from 'i18next';
import { TEXT_MODES, type ColumnFilterSpec } from '../lib/columnFilter';
import type { ConfigBackupRow } from '../types/api';
import { BACKUP_STANDINGS, backupStanding } from '../lib/configBackupMarks';
import { AUTO_SAVE_FILTERS, autoSaveStanding, canAutoSave } from './configAutoSave';
import { stateOf } from './configBackupList';

/** The URL's word for "no model". No model Yagra offers is spelled this way. */
export const NO_MODEL = '-';

export function configBackupFilters(
  t: TFunction,
  models: readonly string[],
  folderOf: (row: ConfigBackupRow) => string,
): Record<string, ColumnFilterSpec<ConfigBackupRow>> {
  // The two switch columns narrow by the switch; how each went is its state column's (decision 30).
  const onOff = ['on', 'off'].map((k) => ({ value: k, label: t(`config.switch.${k}`) }));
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
    backup: {
      kind: 'enum',
      options: onOff,
      readValue: (r) => (r.enabled ? 'on' : 'off'),
      allLabel: t('config.list.state.all'),
      counts: 'client',
    },
    state: {
      kind: 'enum',
      options: BACKUP_STANDINGS.map((k) => ({ value: k, label: t(`config.list.standing.${k}`) })),
      // A node not backed up is none of these: it sorts after them all.
      readValue: (r) => (r.enabled ? backupStanding(r) : stateOf(r)),
      allLabel: t('config.list.state.all'),
      counts: 'client',
    },
    autoSave: {
      kind: 'enum',
      options: onOff,
      readValue: (r) => (canAutoSave(r) ? (r.auto_save ? 'on' : 'off') : undefined),
      allLabel: t('config.list.state.all'),
      counts: 'client',
    },
    autoSaveState: {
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
