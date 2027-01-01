// SPDX-License-Identifier: AGPL-3.0-only
// Like RankedBars, but each value is a signed delta: the bar width is proportional to the
// magnitude and the value reads with a ▲/▼ and sign. Powers traffic spikes/drops. The fill is a
// series color (a delta direction is not a node status), passed in by the widget.

import { useTranslation } from 'react-i18next';
import { DrillLink } from '../../components/ui/DrillLink';
import { DiamondIcon, TriangleDownIcon, TriangleUpIcon } from '../../components/ui/icons';
import './DeltaBars.css';

export interface DeltaRow {
  label: string;
  /** Signed magnitude (drives bar width via |value| and the ▲/▼ via sign). */
  value: number;
  /** Right-aligned display (e.g. "▲ +1.2 Gbps"); defaults to the signed number. */
  valueText?: string;
  /** The screen narrowed to this row (ADR-250). The whole row becomes the link. */
  href?: string;
}

interface Props {
  rows: DeltaRow[];
  /** Fill color (CSS var); default series-4. */
  color?: string;
  empty?: string;
  /** The backend's `partial` flag — see [`RankedBars`]'s prop of the same name. */
  partial?: boolean;
}

export function DeltaBars({ rows, color = 'var(--series-4)', empty, partial }: Props) {
  const { t } = useTranslation('dashboard');
  if (rows.length === 0) return <p className="muted">{empty ?? t('primitives.deltaBars.empty')}</p>;
  const peak = Math.max(...rows.map((r) => Math.abs(r.value)), 0);
  return (
    <>
      {partial && <p className="rankedbars-partial">{t('primitives.rankedBars.partial')}</p>}
      <ul className="deltabars">
        {rows.map((r) => {
        const pct = peak > 0 ? Math.max(0, Math.min(100, (Math.abs(r.value) / peak) * 100)) : 0;
        const Arrow = r.value > 0 ? TriangleUpIcon : r.value < 0 ? TriangleDownIcon : DiamondIcon;
        return (
          <li key={r.label}>
            <DrillLink to={r.href} className="deltabar">
            <span className="deltabar-label" title={r.label}>
              {r.label}
            </span>
            <span className="deltabar-track">
              <span className="deltabar-fill" style={{ width: `${pct}%`, background: color }} />
            </span>
            <span className="deltabar-value">
              <span className="deltabar-arrow" aria-hidden="true">
                <Arrow className="glyph" />
              </span>
                {r.valueText ?? String(r.value)}
              </span>
            </DrillLink>
            </li>
          );
        })}
      </ul>
    </>
  );
}
