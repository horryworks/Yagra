// SPDX-License-Identifier: AGPL-3.0-only
// Where one step of a run stands, as a mark. The words beside it say the same, so it is hidden from
// a screen reader.

import { CheckIcon, ChevronRightIcon, CloseIcon, DotIcon } from './icons';

export type StepIs = 'done' | 'now' | 'waiting' | 'failed';

const MARK = {
  done: CheckIcon,
  now: ChevronRightIcon,
  waiting: DotIcon,
  failed: CloseIcon,
} as const satisfies Record<StepIs, unknown>;

export function StepMark({ is }: { is: StepIs }) {
  const Mark = MARK[is];
  return <Mark className="glyph" />;
}
