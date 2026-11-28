// SPDX-License-Identifier: AGPL-3.0-only
// Reusable chart time-range selector — the canonical duration/range picker for the whole app.
// A joined segmented control of presets (1h 6h 24h 7d 30d 90d) followed by a calendar button that
// opens a custom-range popover (quick chips + From/To). Every chart window reuses THIS component
// rather than re-inventing a button row. Node detail draws exactly one, at the right end of its tab
// row, and every chart and the availability graph below follow it (ADR-272).
//
// The range model generalizes the old "seconds back from now" to an explicit window so custom
// (absolute) ranges work. Relative ranges re-resolve `now` on each `resolveRange` call (so a polling
// interval slides the window); absolute ranges hold fixed bounds.

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { CalendarIcon } from '../ui/icons';
import { localInputToUnix, unixToLocalInput } from '../../lib/format';
import { wallClock } from '../../lib/timeZone';
import './RangeControl.css';
import { DateTimeInput } from '../ui/WallTimeInput';

export type Range =
  | { kind: 'relative'; secs: number } // presets and relative quick-picks
  | { kind: 'absolute'; from: number; to: number }; // custom range (unix seconds)

/** Segmented presets — the single source of truth for the chart time-windows. */
export const RANGES: { label: string; secs: number }[] = [
  { label: '1h', secs: 3600 },
  { label: '6h', secs: 6 * 3600 },
  { label: '24h', secs: 24 * 3600 },
  { label: '7d', secs: 7 * 86400 },
  // The availability graph's two longer periods (ADR-272 decision 2): one control drives both it
  // and the charts, so the presets are the union of the two lists that used to sit side by side.
  { label: '30d', secs: 30 * 86400 },
  { label: '90d', secs: 90 * 86400 },
];

/** Popover quick-chips — the presets plus 3d, which left the row to keep it to six buttons. */
const QUICK_CHIPS: { label: string; secs: number }[] = [
  ...RANGES.slice(0, 3),
  { label: '3d', secs: 3 * 86400 },
  ...RANGES.slice(3),
];

/** Default selection used by every consumer's initial state (the first preset, relative). */
export const DEFAULT_RANGE: Range = { kind: 'relative', secs: RANGES[0].secs };

/** Resolve a Range to concrete unix-second bounds. Relative re-reads `now` each call (so a polling
 *  interval naturally advances the window); absolute returns its fixed bounds unchanged. */
export function resolveRange(range: Range): { from: number; to: number } {
  if (range.kind === 'absolute') return { from: range.from, to: range.to };
  const to = Math.floor(Date.now() / 1000);
  return { from: to - range.secs, to };
}

// There is deliberately no URL-param form of the range. `useRangeStore` (store.ts) already persists
// it to sessionStorage, which is what "a reload restores the same window" needs, and it is shared
// across the Overview / Interfaces / Flow / DNS panes. A second copy in the query string would be a
// second source of truth for one piece of state, with the two free to disagree on any navigation
// that sets only one. (`lib/filterParams.ts` does use search params — a list's filters have no store
// behind them, so there the URL *is* the single source. That file states the rule in general.)

/** Two-digit zero pad, for the local-time inputs. Exported for its test. */
export const pad2 = (n: number) => String(n).padStart(2, '0');

/** Compact range readout for the calendar button, e.g. "6/12 12:00–6/17 09:30", in the display
 *  zone (ADR-221). */
// TODO(i18n): M/D HH:MM ordering is hardcoded; route through a formatting layer when localization lands.
export function formatCompactRange(from: number, to: number): string {
  const fmt = (s: number) => {
    const w = wallClock(s * 1000);
    return `${w.month}/${w.day} ${pad2(w.hour)}:${pad2(w.minute)}`;
  };
  return `${fmt(from)}–${fmt(to)}`;
}

/** unix seconds → 'YYYY-MM-DDTHH:MM' for an <input type="datetime-local">, in the display zone.
 *  Re-exported from `lib/format`, where its inverse lives. */
export { unixToLocalInput };

/** Whether the From/To draft inputs form a valid absolute window (both parse, from < to). */
export function rangeInputsValid(fromStr: string, toStr: string): boolean {
  const from = localInputToUnix(fromStr);
  const to = localInputToUnix(toStr);
  return from != null && to != null && from < to;
}

interface Props {
  value: Range;
  onChange: (range: Range) => void;
}

export function RangeControl({ value, onChange }: Props) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [draftFrom, setDraftFrom] = useState('');
  const [draftTo, setDraftTo] = useState('');
  const ref = useRef<HTMLDivElement>(null);

  // Close on outside-click (mousedown, like UserMenu) and Esc (like Modal) — only while open.
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);

  // Picking a preset/chip commits a relative range and closes the popover.
  const selectPreset = (secs: number) => {
    onChange({ kind: 'relative', secs });
    setOpen(false);
  };

  const togglePopover = () => {
    if (open) {
      setOpen(false);
      return;
    }
    // Seed the From/To inputs from the current window so the popover opens on a sensible range.
    const { from, to } = resolveRange(value);
    setDraftFrom(unixToLocalInput(from));
    setDraftTo(unixToLocalInput(to));
    setOpen(true);
  };

  const applyEnabled = rangeInputsValid(draftFrom, draftTo);
  const apply = () => {
    const from = localInputToUnix(draftFrom);
    const to = localInputToUnix(draftTo);
    if (from == null || to == null || from >= to) return; // guarded; Apply is disabled when invalid
    onChange({ kind: 'absolute', from, to });
    setOpen(false);
  };

  return (
    <div className="rc" ref={ref}>
      <div className="rc-seg" role="group" aria-label={t('range.timeRange')}>
        {RANGES.map((r) => {
          const active = value.kind === 'relative' && value.secs === r.secs;
          return (
            <button
              key={r.secs}
              type="button"
              className={`rc-seg-btn${active ? ' active' : ''}`}
              aria-pressed={active}
              onClick={() => selectPreset(r.secs)}
            >
              {r.label}
            </button>
          );
        })}
      </div>

      <button
        type="button"
        className={`rc-cal${value.kind === 'absolute' ? ' active' : ''}`}
        aria-label={t('range.custom')}
        aria-expanded={open}
        title={t('range.custom')}
        onClick={togglePopover}
      >
        <CalendarIcon className="rc-cal-icon" width={14} height={14} />
        {value.kind === 'absolute' && (
          <span className="rc-cal-readout">{formatCompactRange(value.from, value.to)}</span>
        )}
      </button>

      {open && (
        <div className="rc-pop" role="dialog" aria-label={t('range.custom')}>
          <div className="rc-pop-sec">
            <div className="rc-pop-label">{t('range.quick')}</div>
            <div className="rc-chips">
              {QUICK_CHIPS.map((c) => {
                const active = value.kind === 'relative' && value.secs === c.secs;
                return (
                  <button
                    key={c.secs}
                    type="button"
                    className={`rc-chip${active ? ' active' : ''}`}
                    onClick={() => selectPreset(c.secs)}
                  >
                    {c.label}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Not a wrapping <label>: the date box carries a calendar button, which a label
              around it would take as its control (ADR-261 Inc.2). Each box is named instead. */}
          <div className="rc-field">
            <span className="rc-field-label" aria-hidden="true">
              {t('range.from')}
            </span>
            <DateTimeInput value={draftFrom} onChange={setDraftFrom} label={t('range.from')} />
          </div>
          <div className="rc-field">
            <span className="rc-field-label" aria-hidden="true">
              {t('range.to')}
            </span>
            <DateTimeInput value={draftTo} onChange={setDraftTo} label={t('range.to')} />
          </div>

          <div className="rc-pop-foot">
            <button type="button" className="rc-btn" onClick={() => setOpen(false)}>
              {t('actions.cancel')}
            </button>
            <button
              type="button"
              className="rc-btn rc-btn-primary"
              disabled={!applyEnabled}
              onClick={apply}
            >
              {t('actions.apply')}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
