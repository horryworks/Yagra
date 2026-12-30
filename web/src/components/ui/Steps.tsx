// SPDX-License-Identifier: AGPL-3.0-only
// Numbered steps carried out on this screen, top to bottom, the button that finishes them in the
// last one (ADR-240 decision 24). `StepFrame` is the other thing: instructions for somewhere else,
// folded until asked for. Each step brings its own label, so the number is all this adds.

import { Children, type ReactNode } from 'react';
import { cx, isShown } from './space';
import { CheckIcon } from './icons';
import './Steps.css';

/** Which of a few steps, each a screen of its own, the person is at. `at` is one past the last when
 *  all are done. */
export function StepBar({ label, steps, at }: { label: string; steps: string[]; at: number }) {
  return (
    <ol className="ui-stepbar" aria-label={label}>
      {steps.map((name, i) => (
        <li
          key={name}
          className={cx(i === at && 'is-now', i < at && 'is-done')}
          aria-current={i === at ? 'step' : undefined}
        >
          <span className="ui-step-n">{i < at ? <CheckIcon /> : i + 1}</span>
          <span>{name}</span>
        </li>
      ))}
    </ol>
  );
}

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
