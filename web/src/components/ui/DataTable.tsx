// SPDX-License-Identifier: AGPL-3.0-only
// High-density, virtualized table (§4: lists assume tens of thousands of rows ⇒ virtual
// scroll + server-side paging; never render the whole set). Generic over the row type. The
// caller fetches pages (keyset) and appends to `rows`; this component windows the DOM with
// @tanstack/react-virtual and calls `onReachEnd` when the user nears the bottom so the
// parent can load the next page.

import { useEffect, useMemo, useRef } from 'react';
import type { MouseEvent, ReactNode } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { useTranslation } from 'react-i18next';
import { useViewportMode } from '../../lib/viewport';
import { columnLabels } from '../../lib/listToolbar';
import { nextSort, type SortState } from '../../lib/tableSort';
import { HeaderFilter, SortHeaderButton } from './HeaderFilter';
import type { ColumnFilterSpec, FilterState } from '../../lib/columnFilter';
import { minTableWidth } from '../../lib/tableWidth';
import { resolveWidths } from '../../lib/columnWidths';
import { columnGroupSpans, type ColumnGroup } from '../../lib/columnGroups';
import type { TableId } from '../../lib/tableIds';
import { ColumnResizeHandles, ColumnWidthReset } from './ColumnResizeHandles';
import { useColumnWidths } from './useColumnWidths';
import { SortableItem, SortableList } from './Sortable';
import { SelectAllBox } from './SelectAllBox';
import { rowPressClass, useRowPress } from './useRowPress';
import './DataTable.css';

/** What a table with no `selection` hands `useRowPress`; no row of it is ever pressed. */
const NONE_SELECTED: ReadonlySet<string> = new Set();

export interface Column<T> {
  key: string;
  header: ReactNode;
  /** Cell renderer. */
  render: (row: T) => ReactNode;
  /** CSS grid track (e.g. '1fr', '120px'). */
  width?: string;
  /** End-align the header + cells (counts, actions). */
  align?: 'right';
  /** Make the header a sort control (design-system §4.1).
   *
   *  Opt-in per column, not per table, because on a keyset-paged list most columns cannot be
   *  sorted honestly — see `lib/tableSort.ts`. A column is sortable when the caller can put the
   *  whole list in order, not when the header would look nice with an arrow. */
  sortable?: boolean;
  /** Put a funnel beside this column's header that opens its filter (ADR-053, ADR-228).
   *
   *  Opt-in per column for the same reason `sortable` is, plus one of its own: a column with an
   *  unbounded value space must not offer a value list at all. `source_ip` is the named example —
   *  ADR-024 calls it out — and a facet query over it would enumerate the internet. */
  filter?: ColumnFilterSpec<T>;
  /** What this column orders by on a browser-held list, when its `filter` does not say (ADR-228
   *  Inc.2, `lib/clientSort.ts`). Read by `useClientSort`, never by this component. */
  sortValue?: (row: T) => string | number | null | undefined;
  /** Draw this column under a heading it shares with its neighbours (ADR-224 Inc.5). One grouped
   *  column gives the whole header a second row. */
  group?: ColumnGroup;
  /** What the header says under a group's heading, where `header` would repeat the group's name.
   *  `header` stays the full name, for every place that has no heading: a card, the phone's filter
   *  sheet, a funnel. */
  groupedHeader?: string;
}

interface Props<T> {
  rows: T[];
  columns: Column<T>[];
  /** What this table is called, so it can remember the widths its operator dragged (ADR-129).
   *
   *  Required, and drawn from the registry in `lib/tableIds.ts` rather than being a free string:
   *  the id is a storage key, so an unregistered spelling would silently remember nothing and two
   *  tables sharing one would apply one screen's widths to another. Neither is a compile error
   *  against `string`; both are against `TableId`. Two tables on one screen need two ids. */
  tableId: TableId;
  rowKey: (row: T) => string;
  /** Called when scrolled near the end (load the next keyset page). */
  onReachEnd?: () => void;
  /** Row click (drill-down). */
  onRowClick?: (row: T) => void;
  /** Which rows `onRowClick` answers, when not every row does: a row it rejects gets no pointer
   *  and no click, so a row that opens nothing does not look as if it would. Every row when left
   *  out. */
  rowClickable?: (row: T) => boolean;
  /** Extra class(es) for one row — for a *state* the row is in, never for layout.
   *
   *  Added by ADR-053 Inc.5 so the Routing tables could keep their `is-muted` row while moving off
   *  hand-rolled `ytable` markup: a disabled channel or rule is dimmed, which is information, and a
   *  migration that silently dropped it would make every rule look live. Deliberately not a style
   *  hook — a class that changed a row's height would break the virtualizer's size estimate. */
  rowClass?: (row: T) => string | undefined;
  empty?: ReactNode;
  /** While the first page is in flight, show a loading placeholder instead of `empty` so an
   *  unloaded table never reads as "no rows". */
  loading?: boolean;
  /** Custom mobile card renderer (ADR-027). On mobile every DataTable renders as variable-height
   *  cards (a fixed multi-column grid can't fit ~390px); without this it falls back to a generic
   *  labeled key→value card built from `columns`. Provide this for a nicer per-screen card. Desktop
   *  always uses the grid. */
  renderCard?: (row: T) => ReactNode;
  /** Estimated card height (mobile card mode) before measurement; keeps the initial scrollbar sane. */
  cardEstimatePx?: number;
  /** The active sort, for the header affordance. Present only when some column is `sortable`.
   *
   *  ⚠️ **This component does not sort `rows`.** It draws the arrow and reports the click; the
   *  caller applies the order. That is deliberate: a keyset-paged table holds the pages that have
   *  been scrolled to, so sorting them here would reorder a prefix and present it as the order.
   *  `lib/tableSort.ts` has the two right answers and which list gets which. */
  sort?: SortState;
  /** Called with the next sort state when a sortable header is clicked. */
  onSortChange?: (next: SortState) => void;
  /** Current filter values, keyed by column key (ADR-053). Supplying this **and**
   *  `onFiltersChange` **and** at least one column with a `filter` spec is what draws the filter
   *  row — so every existing caller renders byte-for-byte what it did before.
   *
   *  ⚠️ Like `sort`, this component does not filter `rows`. It draws the controls and reports the
   *  change; the caller decides whether that means a client-side predicate
   *  (`lib/filterPredicate.ts`) or a query parameter. On a keyset-paged list only the caller knows
   *  which pages it holds, so filtering here would narrow a prefix and present it as the answer. */
  filters?: FilterState;
  onFiltersChange?: (next: FilterState) => void;
  /** Facet counts per column key, when the caller has them. See `lib/filterCounts.ts` for the
   *  counting rule — counts must exclude the column's own filter. */
  filterCounts?: Record<string, Record<string, number>>;
  /** Told which column's popover just opened, so a server-side caller can fetch that column's
   *  counts on demand instead of on every page load (ADR-023). */
  onFilterOpen?: (columnKey: string) => void;
  /** An editor that grows under a row when it is open, or `null` for a row that is not (ADR-053
   *  Inc.6 decision H). Metric sets and Device profiles both work this way.
   *
   *  ⚠️ **Supplying this switches the whole desktop body to *measured* heights.** Every row is then
   *  sized by a `ResizeObserver` rather than by the 44px estimate — the same path mobile cards have
   *  always used, not a new mechanism. That is the trade: an expandable table cannot also have a
   *  fixed-size virtualizer, so a table that does not need expansion must not pass this. */
  expanded?: (row: T) => ReactNode | null;
  /** The `rowKey` of the open row, or `null`. **Required for `expanded` to behave**, and it is not
   *  merely informational: a measured height is cached per row key, so a row that collapses keeps
   *  reserving its expanded height until the cache is dropped. This value changing is what triggers
   *  that. One key rather than a set because both callers open exactly one row at a time. */
  expandedKey?: string | null;
  /** Let each row be as tall as its content instead of the standard 44px (ADR-078 Inc.5).
   *
   *  For a table where one cell names a *variable number* of things — the alert-rule Scope column
   *  lists every profile a rule targets, one per line — a fixed row is a truncation rule in
   *  disguise: the names past the first are ellipsed away, and so is the "and N more" that was
   *  supposed to admit it. Opt in and the column can stack.
   *
   *  ⚠️ **This switches the desktop body to *measured* heights**, the same path cards and
   *  `expanded` already take: 44px stops being a promise the virtualizer relies on and becomes
   *  the pre-measurement estimate. Do not pass it to a table whose rows are uniform — the fixed
   *  path is cheaper, and it is what the data-table standard asks for (design-system §4.1). */
  autoRowHeight?: boolean;
  /** Let the operator put the rows in order by dragging (ADR-255). A column then draws
   *  `<DragGrip>` from `Sortable.tsx` at the row's left; nothing else on the row starts a drag.
   *
   *  ⚠️ Like `sort`, this component does not reorder `rows`: it reports the new order of the row
   *  keys and the caller saves it. Pass it only while the whole list is on screen in the order
   *  being edited — not narrowed by a filter, not sorted by another column — or a drag would move
   *  a row somewhere other than where the operator saw it go. Not with `expanded`. */
  sortable?: {
    onReorder: (keys: string[]) => void;
    /** What a screen reader calls a row while it is moved. */
    nameOf: (row: T) => string;
    /** While a save is in flight: the grips stay drawn but do not start a drag. */
    disabled?: boolean;
  };
  /** Rows the operator ticks for a bulk action (ADR-256). The table draws the first column itself:
   *  a box per row and, over them, one box that selects every row on screen or clears them all.
   *  A screen never writes its own checkbox column or its own "select all" — `selectAll.test.ts`
   *  fails the build for either. Keys are `rowKey`. On a phone the box sits in a row above the
   *  cards, because a card repeats the header and a box there would select every row from any
   *  card. A press anywhere on the row ticks it and Shift+click takes a run of rows
   *  (`useRowPress`); a table with an `onRowClick` too keeps that for the plain click. ⚠️ A `renderCard` must draw the row's own box itself; none of the selecting tables
   *  has one today. */
  selection?: {
    selected: ReadonlySet<string>;
    onChange: (next: Set<string>) => void;
    /** A row this answers false for draws no box and is never selected by the header. */
    isSelectable?: (row: T) => boolean;
    /** What a screen reader calls the row's box. */
    nameOf: (row: T) => string;
    /** While a bulk action is in flight. */
    disabled?: boolean;
  };
  /** One row after the last that is not one of `rows`: never sorted, filtered, counted or
   *  virtualized, and drawn even when `rows` is empty (the routing catch-all, ADR-262 decision 12).
   *  Its cells are keyed by column key; a column it does not name is left empty. On a phone it is
   *  a card like the others, after them. */
  pinnedRow?: { key: string; cells: Partial<Record<string, ReactNode>> };
}

const ROW_PX = 44; // comfortable-dense row height (matches the v2 .ytable standard)
const CARD_PX = 110; // default estimate for a mobile card before it is measured

export function DataTable<T>({
  rows,
  columns: ownColumns,
  tableId,
  rowKey,
  onReachEnd,
  onRowClick,
  rowClickable,
  rowClass,
  empty,
  loading,
  renderCard,
  cardEstimatePx = CARD_PX,
  sort,
  onSortChange,
  filters,
  onFiltersChange,
  filterCounts,
  onFilterOpen,
  expanded,
  expandedKey,
  autoRowHeight,
  sortable,
  selection,
  pinnedRow,
}: Props<T>) {
  const { t } = useTranslation();
  // Card mode whenever we're in mobile layout (respects the uiMode='desktop' override): the desktop
  // grid can't fit ~390px. A custom `renderCard` wins; otherwise a generic labeled card is built
  // from the columns. Desktop is byte-for-byte its previous grid self.
  const cardMode = useViewportMode() === 'mobile';
  // The rows the header box acts on: on screen (the caller has already filtered `rows`) and
  // tickable (ADR-256 decision 2).
  const isSelectable = selection?.isSelectable;
  const selectableKeys = useMemo(
    () => (selection ? rows.filter((r) => isSelectable?.(r) ?? true).map(rowKey) : []),
    [selection, rows, isSelectable, rowKey],
  );
  const press = useRowPress(
    selectableKeys,
    selection?.selected ?? NONE_SELECTED,
    selection?.onChange,
    selection?.disabled,
  );
  // The selection column is an ordinary first column, so the grids, the widths and the generic
  // card all treat it like any other. Its header is the box on a desktop and plain text on a
  // phone, where the box moves above the cards.
  const columns = useMemo<Column<T>[]>(() => {
    if (!selection) return ownColumns;
    const select: Column<T> = {
      key: '__select',
      header: cardMode ? (
        t('select.column')
      ) : (
        <SelectAllBox
          visibleKeys={selectableKeys}
          selected={selection.selected}
          onChange={selection.onChange}
          disabled={selection.disabled}
        />
      ),
      width: '40px',
      render: (row) =>
        (selection.isSelectable?.(row) ?? true) ? (
          <input
            type="checkbox"
            className="dt-select-box"
            aria-label={t('select.row', { name: selection.nameOf(row) })}
            checked={selection.selected.has(rowKey(row))}
            disabled={selection.disabled}
            onChange={(e) => press.onBox(e, rowKey(row))}
            onClick={(e) => e.stopPropagation()}
          />
        ) : null,
    };
    return [select, ...ownColumns];
  }, [selection, ownColumns, cardMode, selectableKeys, press, rowKey, t]);
  const scrollRef = useRef<HTMLDivElement>(null);
  // ⚠️ ONE const, used by THREE grids: `.dt-head`, `.dt-filters` and every `.dt-row`. If they ever
  // disagree the filter controls sit under the wrong columns, and nothing catches it — `.tsx` tests
  // never run (see .claude/rules/testing.md), so this shared binding IS the guard. Do not compute a
  // fourth grid template anywhere else, and do not let a track become `auto`: an `auto` track sizes
  // to its own content, so the three grids would resolve to different widths from the same string.
  // The operator's own widths, laid over what the columns declare (ADR-129). 🚨 **`sized` is the
  // single input both the template below and `minTableWidth` read**, so a dragged column cannot
  // reach one of them and not the other — which is the whole content of the ADR-054 rule. It is
  // the array `columns` itself whenever nothing has been dragged, so a table nobody has touched
  // renders byte-for-byte what it always did.
  const resize = useColumnWidths(tableId);
  const sized = useMemo(() => resolveWidths(columns, resize.widths), [columns, resize.widths]);
  const template = sized.map((c) => c.width ?? '1fr').join(' ');
  // ⚠️ …and the shared string is **not** enough on its own (ADR-054). Three grids resolve the same
  // template to different track widths once the pane is narrower than the columns need: a `1fr`
  // track then collapses to the item's min-content contribution, which here is only its padding —
  // 28px in `.dt-h`, 16px in `.dt-f` — so the header and the filter row (since removed, ADR-228)
  // landed their grid lines 12px apart and the last columns were drawn past the edge of an `overflow: hidden` box, where
  // nothing could reach them. Handing all three the same `min-width` removes the room to differ and
  // turns the overflow into a scroll. Inert while the pane is wide enough, which is why the tables
  // that already fit are untouched.
  const minWidth = minTableWidth(sized);
  const widthStyle = minWidth > 0 ? { minWidth: `${minWidth}px` } : undefined;
  const groups = useMemo(() => columnGroupSpans(columns), [columns]);
  // The row the column headers, their grips and the reset control share: under the group headings.
  const headRow = groups.length > 0 ? 2 : 1;
  // One element per shaded group, in the header and in every row: it lies behind the cells and
  // takes no grid cell of its own, so the cells still place themselves.
  const bands = groups
    .filter((g) => g.shaded)
    .map((g) => (
      <div
        key={`band-${g.from}`}
        className="dt-band"
        style={{ gridColumn: `${g.from} / ${g.to}` }}
        aria-hidden="true"
      />
    ));
  // Heights are measured whenever they can vary — mobile cards always, an expandable table because
  // the open row is several times a closed one, and an `autoRowHeight` table because one of its
  // cells stacks. Elsewhere the fixed 44px estimate stands, so the existing tables keep the cheaper
  // path. `estimateSize` stays 44 either way: it is the pre-measurement guess that keeps the
  // initial scrollbar sane, not the final height.
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => (cardMode ? cardEstimatePx : ROW_PX),
    overscan: 12,
    // A measured height belongs to the row, not to its position. Keyed by index (the default),
    // a row removed by a reload hands its height to the row that slides into its place: marking a
    // site's last gap as intentional took the open site off the list, and the next site kept the
    // expanded site's height as a grey band with nothing in it. The open row's key does not change
    // on a reload, so the effect below never runs to repair it.
    getItemKey: (index) => {
      const row = rows[index];
      return row === undefined ? index : rowKey(row);
    },
  });

  // Re-measure when the open row changes. Without this a row that has been collapsed keeps the
  // height it had while open — the list stays full of gaps, which reads as a rendering bug rather
  // than as a stale cache. A no-op for a table with no expansion, and the dependency never changes
  // there.
  //
  // 🚨 **Only the rows that changed, never `measure()`** (ADR-203). `measure()` forgets every size,
  // and the previous open row — closed by this very click, and usually scrolled out of the rendered
  // window by then — fell back to the estimate with nothing compensating: every row on screen,
  // the one just clicked included, moved up by its extra height. `resizeItem` compensates by itself
  // for a row above the scroll offset, so each row is told its own new size:
  //  - a row that is rendered is measured, through `resizeItem` rather than `measureElement` — a
  //    row that stays mounted is never handed to `measureElement` again (its ref callback does not
  //    re-run), and `measureElement` skips its measurement while the virtualizer thinks a scroll is
  //    under way, which opening a row causes (ADR-179 Inc.3);
  //  - the row that closed is set to the estimate when it is not rendered. It is measured for real
  //    when it next renders.
  const previousOpen = useRef<string | null | undefined>(expandedKey);
  useEffect(() => {
    if (!expanded) return;
    const closed = previousOpen.current;
    previousOpen.current = expandedKey;
    const frame = requestAnimationFrame(() => {
      const scroller = scrollRef.current;
      if (!scroller) return;
      const rendered = new Set<number>();
      scroller.querySelectorAll<HTMLElement>('[data-index]').forEach((el) => {
        const index = Number(el.dataset.index);
        if (!Number.isInteger(index)) return;
        rendered.add(index);
        virtualizer.resizeItem(index, el.getBoundingClientRect().height);
      });
      if (closed == null || closed === expandedKey) return;
      const index = rows.findIndex((r) => rowKey(r) === closed);
      if (index >= 0 && !rendered.has(index)) {
        virtualizer.resizeItem(index, cardMode ? cardEstimatePx : ROW_PX);
      }
    });
    return () => cancelAnimationFrame(frame);
    // `virtualizer` is stable for the life of the component; including it would re-run this on
    // every scroll frame. `rows`, `rowKey` and the size are read at the moment the open row changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [expandedKey]);

  // Funnels draw only when the caller asked for filtering AND the column opted in (ADR-228). There
  // is no open/closed state any more: a funnel takes no room, so it has nothing to hide.
  const filtering = !!filters && !!onFiltersChange;
  // The accessible name has to be a string, and `header` is a ReactNode. Every filterable column's
  // header is a `t()` string today; the key is a readable last resort rather than an empty label.
  // `columnLabels` is the one copy of that rule — the phone's filter sheet names columns with it too.
  const filterLabels = useMemo(() => columnLabels(columns), [columns]);

  const items = virtualizer.getVirtualItems();
  // Fire the page-load callback once the last virtual row is within view of the end.
  if (onReachEnd && rows.length > 0) {
    const last = items[items.length - 1];
    if (last && last.index >= rows.length - 1) onReachEnd();
  }

  return (
    <div className="dt">
      {!cardMode && (
        <div
          className={groups.length > 0 ? 'dt-head dt-head-grouped' : 'dt-head'}
          style={{ gridTemplateColumns: template, ...widthStyle }}
        >
          {bands}
          {groups.map((g) => (
            <div
              key={`group-${g.from}`}
              className="dt-group-h"
              style={{ gridColumn: `${g.from} / ${g.to}` }}
            >
              <span>{g.label}</span>
            </div>
          ))}
          {columns.map((c, i) => {
            const cls = c.align === 'right' ? 'dt-h right' : 'dt-h';
            // ⚠️ **Both axes, and the row is the half that bites.** The resize grips below are
            // placed at an explicit row AND column; an item given only `grid-column` is still
            // auto-placed down the rows, so it lands in the first row where that column is free —
            // which is row 2, because the grip has row 1. The whole header then renders one band
            // lower. Shipped that way once (ADR-129); the data rows still auto-place, because
            // they carry no grips.
            const at = { gridColumn: i + 1, gridRow: headRow };
            const short = c.group && c.groupedHeader;
            const sortable = !!(c.sortable && sort && onSortChange);
            const label = sortable ? (
              <SortHeaderButton
                active={sort!.by === c.key ? sort!.dir : null}
                onClick={() => onSortChange!(nextSort(sort!, c.key))}
                name={short ? `${c.group!.label}: ${short}` : undefined}
              >
                {short || c.header}
              </SortHeaderButton>
            ) : (
              short || c.header
            );
            const filter = filtering && c.filter;
            if (!filter) {
              return (
                <div key={c.key} className={cls} style={at}>
                  {label}
                </div>
              );
            }
            // A filterable column carries its funnel beside the label (ADR-228). Siblings, never
            // nested: a button inside the sort button is invalid markup.
            return (
              <div key={c.key} className={`${cls} hcell`} style={at}>
                {/* The title carries the whole name: the funnel takes room from a narrow label. */}
                <span className="hcell-label" title={filterLabels[c.key]}>
                  {label}
                </span>
                <HeaderFilter
                  spec={filter}
                  value={filters![c.key] ?? ''}
                  onChange={(next) => onFiltersChange!({ ...filters!, [c.key]: next })}
                  counts={filterCounts?.[c.key]}
                  label={filterLabels[c.key] ?? c.key}
                  align={c.align === 'right' ? 'end' : 'start'}
                  onOpen={onFilterOpen ? () => onFilterOpen(c.key) : undefined}
                />
              </div>
            );
          })}
          <ColumnResizeHandles control={resize} columns={columns} labels={filterLabels} row={headRow} />
          <ColumnWidthReset control={resize} columnCount={columns.length} row={headRow} />
        </div>
      )}
      {selection && cardMode && rows.length > 0 && (
        <div className="dt-selectall">
          <SelectAllBox
            visibleKeys={selectableKeys}
            selected={selection.selected}
            onChange={selection.onChange}
            disabled={selection.disabled}
            className="dt-selectall-label"
          >
            <span>{t('select.all')}</span>
            <span className="dt-selectall-count">
              {t('select.count', {
                n: selectableKeys.filter((k) => selection.selected.has(k)).length,
                total: selectableKeys.length,
              })}
            </span>
          </SelectAllBox>
        </div>
      )}
      {/* The scroller carries the same floor as the two grids above it, or the rows would stop
          short of the header the moment the table is scrolled sideways. Not in card mode: cards
          stack to the viewport, and a 1,300px floor on a phone would invent a horizontal scroll
          for a layout that has no columns to hold up. */}
      <div className="dt-scroll scroll-y" ref={scrollRef} style={cardMode ? undefined : widthStyle}>
        {rows.length === 0 ? (
          <div className="dt-empty">{loading ? t('loading') : (empty ?? t('noRows'))}</div>
        ) : (
          <SortableBody sortable={sortable} rows={rows} rowKey={rowKey}>
          <div className="dt-body" style={{ height: virtualizer.getTotalSize() }}>
            {items.map((vi) => {
              const row = rows[vi.index];
              const open =
                onRowClick && (rowClickable?.(row) ?? true) ? () => onRowClick(row) : undefined;
              const onClick = selection
                ? (e: MouseEvent<HTMLElement>) => {
                    if (open && !e.shiftKey && !e.ctrlKey && !e.metaKey) open();
                    else press.onRow(e, rowKey(row));
                  }
                : open;
              const onMouseDown = selection ? press.onRowMouseDown : undefined;
              const pressCls = selection
                ? rowPressClass(isSelectable?.(row) ?? true, selection.selected.has(rowKey(row)))
                : '';
              const cardCls = ['dt-card', open ? 'clickable' : '', pressCls].filter(Boolean).join(' ');
              if (cardMode) {
                // Variable-height card: measured by the virtualizer (data-index + measureElement).
                const cardBody = renderCard ? (
                      renderCard(row)
                    ) : (
                      // Generic fallback card: each column as a labeled key→value pair.
                      <dl className="dt-card-auto">
                        {columns.map((c) => (
                          <div key={c.key} className="dt-card-pair">
                            <dt className="dt-card-k">{c.header}</dt>
                            <dd className="dt-card-v">{c.render(row)}</dd>
                          </div>
                        ))}
                      </dl>
                    );
                if (sortable) {
                  return (
                    <SortableItem
                      key={rowKey(row)}
                      id={rowKey(row)}
                      data-index={vi.index}
                      extraRef={virtualizer.measureElement}
                      className={cardCls}
                      offsetY={vi.start}
                      disabled={sortable.disabled}
                      onClick={onClick}
                      onMouseDown={onMouseDown}
                    >
                      {cardBody}
                    </SortableItem>
                  );
                }
                return (
                  <div
                    key={rowKey(row)}
                    data-index={vi.index}
                    ref={virtualizer.measureElement}
                    className={cardCls}
                    style={{ transform: `translateY(${vi.start}px)` }}
                    onClick={onClick}
                    onMouseDown={onMouseDown}
                  >
                    {cardBody}
                  </div>
                );
              }
              const cells = columns.map((c) => (
                <div key={c.key} className={c.align === 'right' ? 'dt-cell right' : 'dt-cell'}>
                  {c.render(row)}
                </div>
              )).concat(bands);
              const rowCls = [
                'dt-row',
                // 🚨 The 44px in `.dt-row` is the virtualizer's position arithmetic, not a
                // decoration — a taller cell without this class overflows into the next row
                // rather than pushing it down.
                autoRowHeight ? 'dt-row-auto' : '',
                open ? 'clickable' : '',
                pressCls,
                rowClass?.(row) ?? '',
              ]
                .filter(Boolean)
                .join(' ');
              if (!expanded && sortable) {
                return (
                  <SortableItem
                    key={rowKey(row)}
                    id={rowKey(row)}
                    data-index={autoRowHeight ? vi.index : undefined}
                    extraRef={autoRowHeight ? virtualizer.measureElement : undefined}
                    className={rowCls}
                    style={{ gridTemplateColumns: template }}
                    offsetY={vi.start}
                    disabled={sortable.disabled}
                    onClick={onClick}
                    onMouseDown={onMouseDown}
                  >
                    {cells}
                  </SortableItem>
                );
              }
              if (!expanded) {
                // `data-index` + the measuring ref only when the caller asked for auto heights:
                // react-virtual reads the attribute to know which index it just measured, and a
                // fixed-size table must not report heights at all or every row would be measured
                // on every scroll frame for an answer that is already known.
                return (
                  <div
                    key={rowKey(row)}
                    data-index={autoRowHeight ? vi.index : undefined}
                    ref={autoRowHeight ? virtualizer.measureElement : undefined}
                    className={rowCls}
                    style={{
                      gridTemplateColumns: template,
                      transform: `translateY(${vi.start}px)`,
                    }}
                    onClick={onClick}
                    onMouseDown={onMouseDown}
                  >
                    {cells}
                  </div>
                );
              }
              // Expandable: the row and its editor share ONE positioned wrapper, and the wrapper is
              // what the virtualizer measures. Two separate virtual items would let a scroll land
              // between a row and its own editor.
              const body = expanded(row);
              return (
                <div
                  key={rowKey(row)}
                  data-index={vi.index}
                  ref={virtualizer.measureElement}
                  className="dt-group"
                  style={{ transform: `translateY(${vi.start}px)` }}
                >
                  <div
                    className={rowCls}
                    style={{ gridTemplateColumns: template }}
                    onClick={onClick}
                    onMouseDown={onMouseDown}
                  >
                    {cells}
                  </div>
                  {body !== null && body !== undefined && (
                    <div className="dt-expansion">{body}</div>
                  )}
                </div>
              );
            })}
          </div>
          </SortableBody>
        )}
      </div>
      {pinnedRow &&
        (cardMode ? (
          <div className="dt-card dt-pinned" data-pinned={pinnedRow.key}>
            <dl className="dt-card-auto">
              {columns.map((c) => (
                <div key={c.key} className="dt-card-pair">
                  <dt className="dt-card-k">{c.header}</dt>
                  <dd className="dt-card-v">{pinnedRow.cells[c.key]}</dd>
                </div>
              ))}
            </dl>
          </div>
        ) : (
          <div
            className="dt-row dt-pinned"
            data-pinned={pinnedRow.key}
            style={{ gridTemplateColumns: template, ...widthStyle }}
          >
            {columns.map((c) => (
              <div key={c.key} className={c.align === 'right' ? 'dt-cell right' : 'dt-cell'}>
                {pinnedRow.cells[c.key]}
              </div>
            ))}
            {bands}
          </div>
        ))}
    </div>
  );
}

/** The drag context around the body when the table is sortable (ADR-255); the body as it is
 *  otherwise, so every table that does not ask renders exactly what it did. */
function SortableBody<T>({
  sortable,
  rows,
  rowKey,
  children,
}: {
  sortable: Props<T>['sortable'];
  rows: T[];
  rowKey: (row: T) => string;
  children: ReactNode;
}) {
  const ids = useMemo(() => rows.map(rowKey), [rows, rowKey]);
  const byKey = useMemo(() => new Map(rows.map((r) => [rowKey(r), r])), [rows, rowKey]);
  if (!sortable) return <>{children}</>;
  return (
    <SortableList
      ids={ids}
      onReorder={sortable.onReorder}
      nameOf={(id) => {
        const row = byKey.get(id);
        return row === undefined ? id : sortable.nameOf(row);
      }}
    >
      {children}
    </SortableList>
  );
}
