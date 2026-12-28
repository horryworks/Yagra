// SPDX-License-Identifier: AGPL-3.0-only
// The CLI logins a config backup tries (ADR-242 decision 11): one row per login in the order tried,
// with a box for SSH and one for telnet. A row is dragged by its grip and never moves when a box is
// ticked; each column's own box ticks or clears the column. What was last seen over a protocol stands
// beside that protocol's box. The rules are `loginPicks.ts`'s.

import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import type { CredentialSummary, Protocol } from '../../types/api';
import { PROTOCOLS } from '../../types/api';
import { toggleOne } from '../../lib/selectAll';
import { SelectAllBox } from '../ui/SelectAllBox';
import { DragGrip, SortableItem, SortableList } from '../ui/Sortable';
import { pickRows, reordered, tickedOver, withTicked, type LoginPick } from './loginPicks';
import './LoginPicker.css';

interface Props {
  /** Every CLI login, in the try order. */
  options: CredentialSummary[];
  picks: LoginPick[];
  onChange: (picks: LoginPick[]) => void;
  disabled?: boolean;
  /** The line shown when there is no login to pick. */
  emptyText: string;
  /** How a login's last try over a protocol ended, drawn beside its ticked box. */
  mark?: (id: string, protocol: Protocol) => ReactNode;
}

export function LoginPicker({ options, picks, onChange, disabled, emptyText, mark }: Props) {
  const { t } = useTranslation('nodes');
  // The rows as last drawn, so the next draw keeps them in place; null until the first press.
  const [held, setHeld] = useState<string[] | null>(null);
  if (options.length === 0) return <p className="login-picker-empty">{emptyText}</p>;

  const rows = pickRows(options, picks, held);
  const names = new Map(options.map((c) => [c.id, c.name]));
  const nameOf = (id: string) => names.get(id) ?? id;
  const ticked = { ssh: tickedOver(picks, 'ssh'), telnet: tickedOver(picks, 'telnet') };
  const tick = (protocol: Protocol, next: ReadonlySet<string>) => {
    setHeld(rows);
    onChange(withTicked(rows, picks, protocol, next));
  };
  const reorder = (next: string[]) => {
    setHeld(next);
    const moved = reordered(next, picks);
    // Moving past a row that is not tried changes where it is drawn, not what is tried.
    if (moved.some((l, i) => l.id !== picks[i]?.id)) onChange(moved);
  };

  let place = 0;
  return (
    <div className="login-picker">
      <div className="login-picker-row login-picker-head">
        <span className="login-picker-name">{t('config.settings.login')}</span>
        {PROTOCOLS.map((p) => (
          <SelectAllBox
            key={p}
            visibleKeys={rows}
            selected={ticked[p]}
            onChange={(next) => tick(p, next)}
            disabled={disabled}
            className="login-picker-cell"
          >
            <span>{t(`config.protocol.${p}`)}</span>
          </SelectAllBox>
        ))}
      </div>
      <SortableList ids={rows} onReorder={reorder} nameOf={nameOf}>
        <ul className="login-picker-list">
          {rows.map((id) => {
            const used = PROTOCOLS.some((p) => ticked[p].has(id));
            return (
              <SortableItem
                key={id}
                id={id}
                as="li"
                disabled={disabled}
                className={used ? 'login-picker-row' : 'login-picker-row unused'}
              >
                <DragGrip name={nameOf(id)} />
                <span className="login-picker-n mono">{used ? ++place : null}</span>
                <span className="login-picker-name">{nameOf(id)}</span>
                {PROTOCOLS.map((p) => (
                  <label key={p} className="login-picker-cell">
                    <input
                      type="checkbox"
                      checked={ticked[p].has(id)}
                      disabled={disabled}
                      aria-label={`${nameOf(id)} ${t(`config.protocol.${p}`)}`}
                      onChange={(e) => tick(p, toggleOne(ticked[p], id, e.target.checked))}
                    />
                    {ticked[p].has(id) && mark?.(id, p)}
                  </label>
                ))}
              </SortableItem>
            );
          })}
        </ul>
      </SortableList>
    </div>
  );
}
