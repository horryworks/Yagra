// SPDX-License-Identifier: AGPL-3.0-only
// The Interfaces list's columns and the grid track each one declares (ADR-129).
//
// WHY THIS FILE EXISTS. This table is not a `DataTable` — its rows are `<button>`s that drive the
// detail dock below it, which is not a shape `DataTable` has (`tabFilters.ts`) — so its template
// lived only in `InterfacesTab.css`, as one declaration shared by `.nd-if-head`, `.nd-if-filters` and
// `.nd-if-row`. A width the operator chooses has to come from TypeScript, so the tracks have to be
// nameable here.
//
// 🚨 **The CSS keeps the same list as its fallback, and `interfaceColumns.test.ts` pins the two
// together.** That is a second copy of a fact, which this repo's rules would normally refuse — it
// is kept deliberately, for the reason ADR-074 decision 2 gives: an inline `grid-template-columns`
// beats every media query, and this table is re-laid-out on a phone
// (`html[data-viewport='mobile'] .nd-if-row` turns it into a named 2×2 grid). So the width is
// passed as an inline **custom property** and the CSS keeps its own declaration — which means the
// CSS needs something to fall back to if the property is ever absent, and a single-column grid is
// not an acceptable answer to that. The test is what stops the two drifting.

/** One column of the Interfaces list. `key` is what a stored width is filed under, and for the six
 *  filterable columns it is also the filter key `tabFilters.ts` uses. */
export interface InterfaceColumn {
  key: string;
  /** The CSS grid track, verbatim — this string goes into `--nd-if-cols`. */
  width: string;
}

/**
 * The thirteen columns, in the order the header draws them.
 *
 * ⚠️ The order is load-bearing twice over: it is the grid, and it is the index a resize grip is
 * placed at — and the header draws its cells in this order (ADR-228). Inserting a column in the middle also means the header cells' explicit `gridColumn`
 * numbers in `InterfacesTab.tsx` move.
 *
 * The numbers themselves are ADR-126's — measured, not estimated — plus ADR-145's NEIGHBORS and
 * ADR-157's ADDRESSES. The note above the declaration in `InterfacesTab.css` explains where each came
 * from; do not change one here without reading it. Four floors grew in ADR-228 Inc.4, when every
 * sortable header began to carry its ▲▼ at rest: if_name 140 → 152, if_alias 88 → 124, speed
 * 84 → 98, duplex 104 → 142. Each fits the header's own name beside the arrow and the funnel,
 * measured in English and Japanese.
 */
export const INTERFACE_COLUMNS: readonly InterfaceColumn[] = [
  { key: 'if_name', width: 'minmax(152px, 1.4fr)' },
  // Beside the name since ADR-201 (user decision): whether the port is up is the first thing read.
  { key: 'oper', width: '94px' },
  { key: 'if_alias', width: 'minmax(124px, 1.3fr)' },
  { key: 'addresses', width: 'minmax(168px, 1fr)' },
  { key: 'neighbors', width: 'minmax(120px, 1fr)' },
  { key: 'media', width: 'minmax(112px, 1fr)' },
  { key: 'speed', width: '98px' },
  { key: 'duplex', width: '142px' },
  // ADR-201. MODE renders from a closed set whose widest word is "not reported"; VLAN is device
  // configuration of any length, so it flexes and ellipsizes, and the dock carries it whole.
  { key: 'mode', width: '112px' },
  { key: 'vlan', width: 'minmax(164px, 1.2fr)' },
  { key: 'throughput', width: '132px' },
  { key: 'in', width: 'minmax(74px, 0.7fr)' },
  { key: 'out', width: 'minmax(74px, 0.7fr)' },
];
