// SPDX-License-Identifier: AGPL-3.0-only
// Numbered steps carried out on this screen, top to bottom, the button that finishes them in the
// last one (ADR-240 decision 24). `StepFrame` is the other thing: instructions for somewhere else,
// folded until asked for. Each step brings its own label, so the number is all this adds.

import { Children, type ReactNode } from 'react';
import { cx, isShown } from './space';
import './Steps.css';

export function Steps({ className, children }: { className?: string; children: ReactNode }) {
  return (
    <ol className={cx('ui-steps', className)}>
      {Children.toArray(children)
        .filter(isShown)
        .map((step, i) => (
          <li className="ui-step" key={i}>
            <span className="ui-step-n" aria-hidden="true">
              {i + 1}
            </span>
            <div className="ui-step-body">{step}</div>
          </li>
        ))}
    </ol>
  );
}
