// SPDX-License-Identifier: AGPL-3.0-only
// Some lines of a device configuration with their line numbers (ADR-301): what a search found, and
// what a config rule's answer comes from.

import type { ReactNode } from 'react';
import type { ConfigSearchLine } from '../../types/api';
import { Marked } from './Marked';
import './ConfigLines.css';

export function ConfigLines({
  lines,
  mark,
  more,
}: {
  lines: readonly ConfigSearchLine[];
  /** Words to mark in the text. */
  mark?: string;
  /** A last row under the text column: how many lines are not shown. */
  more?: ReactNode;
}) {
  return (
    <div className="cfg-lines">
      {lines.map((l) => (
        <div className="cfg-line" key={l.n}>
          <span className="cfg-line-n">{l.n}</span>
          <span className="cfg-line-text">
            {mark ? (
              <Marked
                text={l.text}
                highlight={{
                  cond: { term: mark, mode: 'contains', not: false },
                  semantics: 'substring',
                  widened: false,
                }}
              />
            ) : (
              l.text
            )}
          </span>
        </div>
      ))}
      {more && (
        <div className="cfg-line muted">
          <span />
          {more}
        </div>
      )}
    </div>
  );
}
