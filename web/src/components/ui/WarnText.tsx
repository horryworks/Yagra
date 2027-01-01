// SPDX-License-Identifier: AGPL-3.0-only
// A metric's meaning is written once, in `metric_meaning.rs`, and marks its caveat with a warning
// sign for the API clients that read it as plain text. On a screen that sign is drawn.

import { Fragment } from 'react';
import { WarningIcon } from './icons';

export function WarnText({ text }: { text: string }) {
  return (
    <>
      {text.split(/\u26a0\ufe0f? ?/).map((part, i) => (
        <Fragment key={i}>
          {i > 0 && (
            <>
              <WarningIcon className="glyph" />{' '}
            </>
          )}
          {part}
        </Fragment>
      ))}
    </>
  );
}
