// SPDX-License-Identifier: AGPL-3.0-only
// A page's tab bar: one underlined row of buttons, each with an optional count chip (ADR-179 decision 9).
//
// Lifted out of Reports, which had it as page CSS, when Discovery needed the same bar — one look for
// "this page has several views", not two that drift. The selection itself is the caller's, and on a
// page it belongs in the URL (`useEnumParam('tab', …)`), so a reload or a shared link opens the same
// view.
//
// `flush` is the bar of a pane whose header and body run edge to edge (node detail): no margin, the
// pane's side padding, and the rule across the whole width.
//
// `end` sits at the bar's right end, outside the tablist (a control there is not a tab). Node detail
// puts its one range control there, so it stays on screen however far the body scrolls (ADR-272).
// On a phone the tabs keep scrolling sideways and `end` takes a line of its own under them.
//
// A row wider than its pane scrolls sideways (ADR-272 Inc.2): by Shift + wheel or a trackpad
// natively, and by dragging it or pressing the arrow keys on a focused tab (`tabsScroll.ts`).

import type { ReactNode } from 'react';
import { cx } from './space';
import { useTabListGestures } from './tabsScroll';
import './Tabs.css';

export interface TabSpec<K extends string> {
  key: K;
  label: string;
  /** Drawn as a chip after the label; omitted when undefined. */
  count?: number;
  /** Something on this tab needs the operator: a dot after the label, and this as its name. */
  warn?: string;
}

export function Tabs<K extends string>({
  tabs,
  active,
  onChange,
  flush,
  end,
}: {
  tabs: readonly TabSpec<K>[];
  active: K;
  onChange: (key: K) => void;
  flush?: boolean;
  end?: ReactNode;
}) {
  const gestures = useTabListGestures();
  const list = tabs.map((tb) => (
        <button
          key={tb.key}
          type="button"
          role="tab"
          aria-selected={active === tb.key}
          className={active === tb.key ? 'ui-tab active' : 'ui-tab'}
          onClick={() => onChange(tb.key)}
        >
          {tb.label}
          {tb.count != null && <span className="ui-tab-count">{tb.count}</span>}
          {tb.warn && (
            <span className="ui-tab-warn" aria-label={tb.warn}>
              ●
            </span>
          )}
        </button>
      ));
  if (end == null || end === false) {
    return (
      <div className={cx('ui-tabs', flush && 'is-flush')} role="tablist" {...gestures}>
        {list}
      </div>
    );
  }
  return (
    <div className={cx('ui-tabs', 'has-end', flush && 'is-flush')}>
      <div className="ui-tabs-list" role="tablist" {...gestures}>
        {list}
      </div>
      <div className="ui-tabs-end">{end}</div>
    </div>
  );
}
