// SPDX-License-Identifier: AGPL-3.0-only
// Outline icon set for the data-table standard (search, type glyphs, row actions, etc.).
// Stroke-based, 24×24 viewBox, `currentColor` — they inherit size/color from the element
// they sit in (icon-button, chip, type tile). One small shared set keeps every list aligned.

import type { SVGProps } from 'react';
import './icons.css';

type IconProps = SVGProps<SVGSVGElement>;

const base = (props: IconProps): IconProps => ({
  viewBox: '0 0 24 24',
  fill: 'none',
  stroke: 'currentColor',
  'aria-hidden': true,
  ...props,
});

export function SearchIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round">
      <circle cx="11" cy="11" r="7" />
      <path d="m20 20-3.5-3.5" />
    </svg>
  );
}

/** A funnel — the inventory tree's one filter button (ADR-177). */
export function FunnelIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinejoin="round">
      <path d="M3 5h18l-7 8.5V19l-4-2v-3.5z" />
    </svg>
  );
}

/** A field of dots — snapping to the grid on the network map (ADR-274). */
export function GridDotsIcon(props: IconProps) {
  return (
    <svg {...base(props)} stroke="none" fill="currentColor">
      {[5, 12, 19].flatMap((y) => [5, 12, 19].map((x) => <circle key={`${x}-${y}`} cx={x} cy={y} r="1.8" />))}
    </svg>
  );
}

/** A loose thread — the nodes that are in no folder. */
export function LooseIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M3 14l6-5 6 6 6-5" />
    </svg>
  );
}

/** Two columns of dots — the grip a row is dragged by (ADR-255). */
export function GripIcon(props: IconProps) {
  return (
    <svg {...base(props)} stroke="none" fill="currentColor">
      {[5, 12, 19].flatMap((y) => [8, 16].map((x) => <circle key={`${x}-${y}`} cx={x} cy={y} r="2" />))}
    </svg>
  );
}

/** A pushpin — a node or folder pinned on the inventory tree (ADR-146). */
export function PinIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9 3h6l-1 6 3 3v2H7v-2l3-3z" />
      <path d="M12 14v7" />
    </svg>
  );
}

/** A globe — a web site outside Yagra. */
export function GlobeIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round">
      <circle cx="12" cy="12" r="9" />
      <path d="M3.6 9h16.8M3.6 15h16.8M12 3c-5 5.5-5 12.5 0 18M12 3c5 5.5 5 12.5 0 18" />
    </svg>
  );
}

/** An open book — documentation. */
export function BookIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 6.5c-2.5-1.6-6-1.9-9-.5v13c3-1.4 6.5-1.1 9 .5 2.5-1.6 6-1.9 9-.5V6c-3-1.4-6.5-1.1-9 .5zM12 6.5v13" />
    </svg>
  );
}

/** The GitHub mark, drawn in the set's own line style. */
export function GitHubIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9 19c-4.3 1.4-4.3-2.5-6-3m12 5v-3.5c0-1 .1-1.4-.5-2 2.8-.3 5.5-1.4 5.5-6a4.6 4.6 0 0 0-1.3-3.2 4.2 4.2 0 0 0-.1-3.2s-1.1-.3-3.5 1.3a12.3 12.3 0 0 0-6.2 0C6.5 2.8 5.4 3.1 5.4 3.1a4.2 4.2 0 0 0-.1 3.2A4.6 4.6 0 0 0 4 9.5c0 4.6 2.7 5.7 5.5 6-.6.6-.6 1.2-.5 2V21" />
    </svg>
  );
}

export function HashIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round">
      <path d="M10 3 8 21M16 3l-2 18M4 8h16M3 16h16" />
    </svg>
  );
}

export function ShieldIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinejoin="round">
      <path d="M12 3l7 3v6c0 4-3 7-7 9-4-2-7-5-7-9V6z" />
      <path d="M9 12l2 2 4-4" strokeLinecap="round" />
    </svg>
  );
}

export function KeyIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="8" cy="8" r="5" />
      <path d="M11.5 11.5 21 21M17 17l3-3M15 19l2-2" />
    </svg>
  );
}

export function LockIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinejoin="round">
      <rect x="4" y="11" width="16" height="9" rx="2" />
      <path d="M8 11V8a4 4 0 0 1 8 0v3" />
    </svg>
  );
}

export function EditIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M4 20h4L19 9l-4-4L4 16z" />
      <path d="M14 6l4 4" />
    </svg>
  );
}

export function TrashIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M3 6h18M8 6V4h8v2M6 6l1 14h10l1-14" />
    </svg>
  );
}

export function CopyIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <rect x="9" y="9" width="11" height="11" rx="2" />
      <path d="M5 15V5a2 2 0 0 1 2-2h10" />
    </svg>
  );
}

export function DownloadIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 3v12M7 10l5 5 5-5M4 20h16" />
    </svg>
  );
}

/** Power / enable-disable toggle (used for account status row actions). */
export function PowerIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 3v9" />
      <path d="M7.5 6.5a7 7 0 1 0 9 0" />
    </svg>
  );
}

/** Open box / package — the node-detail eyebrow glyph (a single node in the inventory). */
export function BoxIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M21 8 12 3 3 8v8l9 5 9-5z" />
      <path d="M3 8l9 5 9-5M12 13v8" />
    </svg>
  );
}

/** A page of text — a node whose configuration is backed up (ADR-210 stage 3). */
export function ConfigFileIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" />
      <path d="M14 3v5h5M9 13h6M9 17h6" />
    </svg>
  );
}

/** Up / down chevrons — stepping a date or time box (ADR-261 Inc.6), and the caret of a button
 *  that opens something. */
export function ChevronUpIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round">
      <path d="M6 15l6-6 6 6" />
    </svg>
  );
}

export function ChevronDownIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round">
      <path d="M6 9l6 6 6-6" />
    </svg>
  );
}

/** On to the next step. */
export function ChevronRightIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9 6l6 6-6 6" />
    </svg>
  );
}

/** Done. */
export function CheckIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round">
      <path d="M5 12.5l4.5 4.5L19 7.5" />
    </svg>
  );
}

/** A paper plane — send. */
export function SendIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M21 3L3 10.5l7 3.5 3.5 7z" />
      <path d="M21 3L10 14" />
    </svg>
  );
}

/** Opens another site in a new tab. */
export function OpenOutsideIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />
    </svg>
  );
}

/** A screen with a graph on it — the way to the public dashboard editor. */
export function PublicBoardIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <rect x="3" y="4" width="18" height="13" rx="2" />
      <path d="M7 12.5l3-3 2.5 2.5L17 8M12 17v3.5M8.5 20.5h7" />
    </svg>
  );
}

/** One turning arrow — load the newer WebUI (ADR-290). */
export function ReloadIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M19 12a7 7 0 1 1-2-4.9L19 9M19 4v5h-5" />
    </svg>
  );
}

/** Double chevrons — collapse / expand the side menu. */
export function ChevronsLeftIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M11 7l-5 5 5 5M18 7l-5 5 5 5" />
    </svg>
  );
}

export function ChevronsRightIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M6 7l5 5-5 5M13 7l5 5-5 5" />
    </svg>
  );
}

/** Calendar — opens the custom date-range popover in RangeControl. */
export function CalendarIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
      <rect x="3.5" y="5" width="17" height="16" rx="2" />
      <path d="M3.5 9.5h17M8 3v4M16 3v4" />
    </svg>
  );
}

/** Wrench — a node/group is in a maintenance window (All Nodes suppression marker). */
export function WrenchIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z" />
    </svg>
  );
}

/** Warning triangle with an exclamation — a non-color status cue (paired with text for a11y). */
export function WarningIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 3.5 21.5 20H2.5z" />
      <path d="M12 9.5v4.5" />
      <path d="M12 17.2v.2" strokeWidth="2.2" />
    </svg>
  );
}

/** A circled "i" — the trigger of an explanation shown only when pressed (`InfoTip`, ADR-200). */
export function InfoIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 11v6" />
      <path d="M12 7.6v.2" strokeWidth="2.4" />
    </svg>
  );
}

/** Bell — notifications, and the active-alerts button in both top bars. */
export function BellIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M13.73 21a2 2 0 0 1-3.46 0" />
      <path d="M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9" />
    </svg>
  );
}

/** A folder — where a node is filed, on the network map. */
export function FolderIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinejoin="round">
      <path d="M3 6.5h6.5l2 2.5H21v9.5H3z" />
    </svg>
  );
}

/** Three dots in a column — the "more actions" overflow-menu trigger on mobile cards.
 * The shared `base` sets fill:none, so the dots override fill explicitly. */
export function MoreIcon(props: IconProps) {
  return (
    <svg {...base(props)}>
      <circle cx="12" cy="5" r="1.7" fill="currentColor" stroke="none" />
      <circle cx="12" cy="12" r="1.7" fill="currentColor" stroke="none" />
      <circle cx="12" cy="19" r="1.7" fill="currentColor" stroke="none" />
    </svg>
  );
}

/** A plug standing on its own, prongs up — a node that does not answer (`unreachable`, ADR-276).
 *  Upright and with a filled body on purpose: the first drawing lay on its side with an outlined
 *  plug and socket, and at the tree's 14px the two rectangles merged into a chain. What reads at
 *  that size is the silhouette — two prongs over a round-bottomed body — so nothing else is drawn. */
export function UnplugIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9 2v5M15 2v5M12 17v5" />
      <path d="M5.5 7h13v3.5a6.5 6.5 0 0 1-13 0z" fill="currentColor" />
    </svg>
  );
}

/** The Wi-Fi mark: three arcs over a dot — an access point's badge (`lib/nodeKind.ts`, user
 *  decision 2026-09-23). Drawn with butt ends and a heavier stroke than the outline set, because it
 *  is read at badge size, where the others' 1.8 would thin to a hairline. */
export function WifiIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.6" strokeLinecap="butt">
      <path d="M1.97 9.47A13.5 13.5 0 0 1 22.03 9.47" />
      <path d="M5.31 12.48A9 9 0 0 1 18.69 12.48" />
      <path d="M8.66 15.49A4.5 4.5 0 0 1 15.34 15.49" />
      <circle cx="12" cy="18.5" r="2" fill="currentColor" stroke="none" />
    </svg>
  );
}

export function PlusIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round">
      <path d="M12 5v14M5 12h14" />
    </svg>
  );
}

export function MinusIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round">
      <path d="M5 12h14" />
    </svg>
  );
}

/** The slash between breadcrumb steps: drawn, because a character sits by its own font's line. */
export function SlashIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round">
      <path d="M8.5 21l7-18" />
    </svg>
  );
}

/** Close, remove, clear. */
export function CloseIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.2" strokeLinecap="round">
      <path d="M6 6l12 12M18 6L6 18" />
    </svg>
  );
}

/** Back to what was before. */
export function ChevronLeftIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
      <path d="M15 6l-6 6 6 6" />
    </svg>
  );
}

/** From this to that: an old value to a new one, a port to its peer, a link to another screen. */
export function ArrowRightIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M4 12h16M14 6l6 6-6 6" />
    </svg>
  );
}

/** Because of: the alert this one comes from. */
export function ArrowLeftIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M20 12H4M10 6l-6 6 6 6" />
    </svg>
  );
}

/** Move to another folder. */
export function ArrowUpRightIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M6.5 17.5l11-11M8.5 6.5h9v9" />
    </svg>
  );
}

/** Up, down and unchanged — a change, filled so it reads at the size of a caption. */
export function TriangleUpIcon(props: IconProps) {
  return (
    <svg {...base(props)} stroke="none" fill="currentColor">
      <path d="M12 5l8.5 14h-17z" />
    </svg>
  );
}

export function TriangleDownIcon(props: IconProps) {
  return (
    <svg {...base(props)} stroke="none" fill="currentColor">
      <path d="M12 19l8.5-14h-17z" />
    </svg>
  );
}

export function DiamondIcon(props: IconProps) {
  return (
    <svg {...base(props)} stroke="none" fill="currentColor">
      <path d="M12 4l8 8-8 8-8-8z" />
    </svg>
  );
}

/** A filled dot — something is set here, or a step that has not begun. */
export function DotIcon(props: IconProps) {
  return (
    <svg {...base(props)} stroke="none" fill="currentColor">
      <circle cx="12" cy="12" r="6" />
    </svg>
  );
}

/** An empty circle — nothing has been collected. */
export function CircleIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.4">
      <circle cx="12" cy="12" r="7" />
    </svg>
  );
}

/** An exclamation mark with no frame, for a disc that is already coloured. */
export function ExclaimIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.8" strokeLinecap="round">
      <path d="M12 5v9M12 19v.01" />
    </svg>
  );
}

/** A gear — one card's own settings. */
export function GearIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="5.5" />
      <circle cx="12" cy="12" r="1.8" />
      <path d="M12 2.5v4M12 17.5v4M2.5 12h4M17.5 12h4M5.3 5.3l2.8 2.8M15.9 15.9l2.8 2.8M18.7 5.3l-2.8 2.8M8.1 15.9l-2.8 2.8" />
    </svg>
  );
}

/** A clock face — how long something takes. */
export function ClockIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 7v5l3.5 2" />
    </svg>
  );
}

/** Two arrows away from each other — give every column its own width back. */
export function ExpandIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M14 4h6v6M10 20H4v-6M20 4L4 20" />
    </svg>
  );
}

/** Lines across a corner — drag to resize. */
export function ResizeCornerIcon(props: IconProps) {
  return (
    <svg {...base(props)} strokeWidth="2.2" strokeLinecap="round">
      <path d="M20 6L6 20M20 13l-7 7" />
    </svg>
  );
}
