// SPDX-License-Identifier: AGPL-3.0-only
// Nodes ▸ Config search (ADR-301). Words in, and out come the devices whose newest backed-up
// configuration holds them in one line, with the lines.
//
// The words live in the history entry's state, not in the address: an address is sent to the web
// server on a reload and written to its log, and somebody may type a secret here. The state still
// survives Back from a node. Secrets are blanked before the search (core, `api/config_search.rs`),
// so words that look for one get a warning rather than a silent "nothing".

import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useNavigate } from 'react-router-dom';
import { api } from '../services/api';
import type { ConfigSearchNode, ConfigSearchResult } from '../types/api';
import { Page } from '../components/ui/Page';
import { PageHeader } from '../components/ui/PageHeader';
import { Button } from '../components/ui/Button';
import { Callout } from '../components/ui/Section';
import { DataTable, type Column } from '../components/ui/DataTable';
import { EmptyState } from '../components/ui/EmptyState';
import { EntityName } from '../components/ui/EntityName';
import { LoadGate } from '../components/ui/LoadGate';
import { Marked } from '../components/ui/Marked';
import { SearchField } from '../components/ui/SearchField';
import { TableToolbar } from '../components/ui/TableToolbar';
import { FolderCell } from '../components/ui/tableCells';
import { useEntityNames } from '../components/ui/entityNames';
import { nodeHref } from '../lib/entityHref';
import { folderPaths } from '../lib/nodeTree';
import { useLoad } from '../lib/useLoad';
import { useCan } from '../store';
import { canSearch, MAX_CHARS, searchedWords } from './configSearch';
import './ConfigSearchPage.css';

export function ConfigSearchPage() {
  const { t } = useTranslation('nodes');
  const location = useLocation();
  const navigate = useNavigate();
  const canConfig = useCan('manage_config');
  const words = searchedWords(location.state);
  const [text, setText] = useState(words ?? '');

  return (
    <Page layout="list">
      <PageHeader
        title={t('nav:nodes.configSearch')}
        trail={[{ label: t('nav:sections.nodes') }, { label: t('nav:nodes.configSearch') }]}
      />
      <LoadGate load={{ block: canConfig ? null : 'forbidden' }} permission="manage_config">
        <TableToolbar>
          <form
            className="cfgs-form"
            onSubmit={(e) => {
              e.preventDefault();
              if (canSearch(text)) navigate('.', { state: { words: text.trim() }, replace: words !== null });
            }}
          >
            <SearchField
              icon
              boxClassName="cfgs-box"
              value={text}
              onChange={(e) => setText(e.target.value)}
              onClear={() => setText('')}
              maxLength={MAX_CHARS}
              placeholder="transport input telnet"
              autoComplete="off"
              spellCheck={false}
            />
            <Button type="submit" variant="primary" disabled={!canSearch(text)}>
              {t('common:actions.search')}
            </Button>
          </form>
        </TableToolbar>
        {/* One mount per search, so the last answer is never shown under new words. */}
        {words !== null && <Results key={location.key} words={words} />}
      </LoadGate>
    </Page>
  );
}

function Results({ words }: { words: string }) {
  const { t } = useTranslation('nodes');
  const { groups } = useEntityNames();
  const found = useLoad(() => api.searchConfigs({ query: words }), [words], {
    initial: null as ConfigSearchResult | null,
    errorFallback: t('configSearch.failed'),
  });
  const { data, loading, error } = found;
  const paths = useMemo(() => folderPaths(groups), [groups]);

  const columns = useMemo<Column<ConfigSearchNode>[]>(
    () => [
      {
        key: 'node',
        header: t('configSearch.cols.node'),
        width: '220px',
        render: (r) => (
          <EntityName name={r.name} id={r.node_id} to={`${nodeHref(r.node_id)}?tab=config`} />
        ),
      },
      {
        key: 'folder',
        header: t('configSearch.cols.folder'),
        width: '200px',
        render: (r) => <FolderCell path={r.group_id ? (paths.get(r.group_id) ?? []) : []} />,
      },
      {
        key: 'lines',
        header: t('configSearch.cols.lines'),
        width: '1fr',
        render: (r) => (
          <div className="cfgs-lines">
            {r.lines.map((l) => (
              <div className="cfgs-line" key={l.n}>
                <span className="cfgs-n">{l.n}</span>
                <span className="cfgs-text">
                  <Marked
                    text={l.text}
                    highlight={{
                      cond: { term: words, mode: 'contains', not: false },
                      semantics: 'substring',
                      widened: false,
                    }}
                  />
                </span>
              </div>
            ))}
            {r.matched_lines > r.lines.length && (
              <div className="cfgs-line muted">
                <span />
                {t('configSearch.moreLines', { count: r.matched_lines - r.lines.length })}
              </div>
            )}
          </div>
        ),
      },
    ],
    [t, paths, words],
  );

  if (error) return <p className="form-error">{error}</p>;
  const nothingBackedUp = data !== null && data.searched + data.not_searched === 0;
  return (
    <LoadGate load={found} permission="manage_config">
      {data?.asks_for_secret && (
        <Callout tone="warning" status>
          {t('configSearch.secret')}
        </Callout>
      )}
      {data && !nothingBackedUp && (
        <p className="muted cfgs-counts" role="status">
          {t('configSearch.counts', {
            matched: data.matched_nodes,
            searched: data.searched,
            notSearched: data.not_searched,
          })}
          {data.matched_nodes > data.nodes.length &&
            ` · ${t('configSearch.truncated', { shown: data.nodes.length })}`}
        </p>
      )}
      <DataTable
        tableId="nodes.configSearch"
        rows={data?.nodes ?? []}
        columns={columns}
        rowKey={(r) => r.node_id}
        autoRowHeight
        loading={loading}
        empty={
          nothingBackedUp ? (
            <EmptyState
              text={t('configSearch.nothingBackedUp')}
              action={<Link to="/nodes/config-backups">{t('nav:nodes.configBackups')}</Link>}
            />
          ) : (
            t('configSearch.none')
          )
        }
      />
    </LoadGate>
  );
}
