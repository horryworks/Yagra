// SPDX-License-Identifier: AGPL-3.0-only
// Reusable table-cell content for the data-table standard (styles in styles/table.css).
// These encode the cell vocabulary the design defines once and every list reuses: sealed
// secrets, copyable mono ids, HTTP status, method chips, two-line timestamps, monograms.

import { useCopy } from '../../lib/useCopy';
import { useTranslation } from 'react-i18next';
import {
  formatExactTime,
  httpStatusLabel,
  httpStatusTone,
  initials,
  relativeTime,
} from '../../lib/format';
import { ClippedText } from './ClippedText';
import { IconButton } from './IconButton';
import { CopyIcon, LockIcon } from './icons';

/** Sealed-secret indicator — secret values are never shown or returned by the API. */
export function SealedSecret() {
  const { t } = useTranslation();
  return (
    <span className="yt-sealed" title={t('sealed')}>
      <LockIcon />
      <span className="yt-dots">••••••</span>
    </span>
  );
}

/** Where a row is filed: the folder's own name, and under it the folders above. Two lines that each
 *  end in an ellipsis, because a whole path on one line cut off the folder itself, and one left to
 *  wrap spilled over the rows beside it. */
export function FolderCell({ path }: { path: readonly string[] }) {
  if (path.length === 0) return <>—</>;
  const above = path.slice(0, -1).join(' / ');
  return (
    <span className="yt-folder" title={path.join(' / ')}>
      <ClippedText text={path[path.length - 1]} />
      {above && <ClippedText text={above} className="yt-folder-above" />}
    </span>
  );
}

/** Mono id, truncated, with a copy button that appears on row hover and flashes "Copied".
 *
 *  The id also goes in a `title`, because truncated is the normal case: `.yt-copy-id` ellipses at
 *  whatever the column is, and a UUID is 36 characters. Copying it was the only way to read it,
 *  which is a strange thing to have to do to answer "is this the token I am looking at". Its
 *  sibling `EntityName` already does this for its raw-id fallback (`yt-entity-raw`); this is the
 *  copy of that idea that had been left without it (ADR-088). */
export function CopyableId({ id }: { id: string }) {
  const { t } = useTranslation();
  const { copied, copy: copyText } = useCopy();
  const copy = () => copyText(id);
  return (
    <span className="yt-copy">
      <span className="yt-copy-id" title={id}>
        {id}
      </span>
      <IconButton
        className="yt-copy-btn"
        title={copied ? t('copy.copied') : t('copy.copyId')}
        onClick={copy}
      >
        <CopyIcon />
      </IconButton>
    </span>
  );
}

/** HTTP status: a dot + mono code + short label, toned on the status palette (2xx/4xx/5xx). */
export function HttpStatus({ status }: { status: number }) {
  const tone = httpStatusTone(status);
  return (
    <span className={`yt-http ${tone}`}>
      <span className="yt-http-dot" />
      <span className="yt-http-code">{status}</span>
      <span className="yt-http-label">{httpStatusLabel(status)}</span>
    </span>
  );
}

/** Neutral mono chip for an HTTP method / pseudo-action (categorical — never tone-colored). */
export function MethodChip({ label }: { label: string }) {
  return <span className="yt-method">{label}</span>;
}

/** Two-line timestamp: exact (mono, primary) + relative (muted). For forensic/log screens. */
export function TimeCell({ iso }: { iso: string }) {
  return (
    <span className="yt-time">
      <span className="yt-time-exact">{formatExactTime(iso)}</span>
      <span className="yt-time-rel">{relativeTime(iso)}</span>
    </span>
  );
}

/** Monogram avatar. `role` colors the ring (categorical); `system` dashes it (unknown user). */
export function Monogram({
  name,
  role,
  lg,
  system,
}: {
  name: string;
  role?: string;
  lg?: boolean;
  system?: boolean;
}) {
  const cls = ['yt-avatar', lg ? 'lg' : '', role ? `role-${role}` : '', system ? 'system' : '']
    .filter(Boolean)
    .join(' ');
  return (
    <span className={cls} title={role ?? name}>
      <span className="yt-avatar-txt">{initials(name)}</span>
    </span>
  );
}
