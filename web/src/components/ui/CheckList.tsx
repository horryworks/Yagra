// SPDX-License-Identifier: AGPL-3.0-only
// A list of boxes, any number of which may be ticked, under one "select all" row in the same frame
// (ADR-256 Inc.3). Each row may carry quiet text after its label, a detail on the right (a count) and
// a mark (a warning badge). A `blocked` row says why it cannot be ticked, and is neither counted nor
// taken by "select all" (Inc.4). Shift+click takes a run of rows (Inc.5).
// The list scrolls inside its frame, so a long one does not push the dialog's buttons away. It is
// named by the `FieldGroup` it sits in.

import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { SelectAllBox } from './SelectAllBox';
import { useRowPress } from './useRowPress';
import './CheckList.css';

export interface CheckItem {
  key: string;
  label: string;
  /** The label is an address or an id. */
  mono?: boolean;
  /** Quiet text after the label: what the row is. */
  sub?: string;
  /** Quiet text at the row's right end. */
  detail?: ReactNode;
  /** Drawn after the label, for a state the row must say (a badge). */
  mark?: ReactNode;
  /** Why this row cannot be ticked, drawn in the row. Its presence closes the box. */
  blocked?: string;
}

interface Props {
  items: readonly CheckItem[];
  selected: ReadonlySet<string>;
  onChange: (next: Set<string>) => void;
  /** Closes every box, for a list that must not change while something runs. */
  disabled?: boolean;
}

export function CheckList({ items, selected, onChange, disabled = false }: Props) {
  const { t } = useTranslation('common');
  const keys = items.filter((i) => i.blocked === undefined).map((i) => i.key);
  const press = useRowPress(keys, selected, onChange, disabled);
  return (
    <div className="checklist">
      <SelectAllBox
        visibleKeys={keys}
        selected={selected}
        onChange={onChange}
        disabled={disabled}
        className="checklist-row checklist-head"
      >
        <span className="checklist-label">{t('select.all')}</span>
        <span className="checklist-detail mono">
          {t('select.count', { n: keys.filter((k) => selected.has(k)).length, total: keys.length })}
        </span>
      </SelectAllBox>
      <ul className="checklist-rows">
        {items.map((i) => (
          <li key={i.key}>
            <label
              className={i.blocked === undefined ? 'checklist-row' : 'checklist-row is-blocked'}
              onClick={(e) => press.onRow(e, i.key)}
              onMouseDown={press.onRowMouseDown}
            >
              <input
                type="checkbox"
                checked={i.blocked === undefined && selected.has(i.key)}
                disabled={disabled || i.blocked !== undefined}
                onChange={(e) => press.onBox(e, i.key)}
              />
              <span className="checklist-label" title={i.sub ? `${i.label} ${i.sub}` : i.label}>
                <span className={i.mono ? 'mono' : undefined}>{i.label}</span>
                {i.sub && <span className="checklist-sub">{i.sub}</span>}
              </span>
              {i.mark}
              {i.blocked !== undefined && <span className="checklist-why">{i.blocked}</span>}
              {i.detail !== undefined && <span className="checklist-detail mono">{i.detail}</span>}
            </label>
          </li>
        ))}
      </ul>
    </div>
  );
}
