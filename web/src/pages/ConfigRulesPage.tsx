// SPDX-License-Identifier: AGPL-3.0-only
// Nodes ▸ Config rules (ADR-301 stage 2). The saved checks over every backed-up configuration and
// how the fleet stands under each; `?rule=` opens one rule's nodes, with the lines.
//
// The leader checks within a minute of a change, so the list reads itself again.

import { useCallback, useMemo, useState } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { Link, useSearchParams } from 'react-router-dom';
import { api, errMsg } from '../services/api';
import type { ConfigRuleNode, ConfigRuleView, ConfigRuleViolations } from '../types/api';
import { Badge } from '../components/ui/Badge';
import { Button } from '../components/ui/Button';
import { ClippedText } from '../components/ui/ClippedText';
import { ConfigLines } from '../components/ui/ConfigLines';
import { ConfirmDeleteModal } from '../components/ui/ConfirmDeleteModal';
import { DataTable, type Column } from '../components/ui/DataTable';
import { EmptyState } from '../components/ui/EmptyState';
import { EntityName } from '../components/ui/EntityName';
import { ListToolbar } from '../components/ui/ListToolbar';
import { LoadGate } from '../components/ui/LoadGate';
import { OverflowMenu } from '../components/ui/OverflowMenu';
import { Page } from '../components/ui/Page';
import { PageHeader } from '../components/ui/PageHeader';
import { EditIcon, PowerIcon, TrashIcon } from '../components/ui/icons';
import { FolderCell } from '../components/ui/tableCells';
import { useEntityNames } from '../components/ui/entityNames';
import { nodeHref } from '../lib/entityHref';
import { SEVERITY_TONE } from '../lib/format';
import { columnLabels } from '../lib/listToolbar';
import { folderPaths } from '../lib/nodeTree';
import { POLL_INTERVAL_MS } from '../lib/sharedPoll';
import { rowActionsWidth } from '../lib/rowActions';
import { useClientFilters } from '../lib/useClientFilters';
import { useClientSort } from '../lib/useClientSort';
import { useLoad } from '../lib/useLoad';
import { useCan, useScope } from '../store';
import { ConfigRuleModal } from './ConfigRuleModal';
import { configRuleFilters, notifyLabel, notifyOf, ruleInput } from './configRules';

/** "Must be absent: ip http server". */
function RuleLine({ rule }: { rule: ConfigRuleView }) {
  const { t } = useTranslation('nodes');
  const must = t(rule.must_exist ? 'configRules.present' : 'configRules.absent');
  return <ClippedText text={`${must}: ${rule.line}`} />;
}

function NotifyBadge({ rule }: { rule: ConfigRuleView }) {
  const { t } = useTranslation('nodes');
  const how = notifyOf(rule);
  const tone = how === 'off' || how === 'list' ? 'neutral' : SEVERITY_TONE[how];
  return <Badge tone={tone}>{notifyLabel(t, rule)}</Badge>;
}

export function ConfigRulesPage() {
  const { t } = useTranslation('nodes');
  const canConfig = useCan('manage_config');
  const [params] = useSearchParams();
  const opened = params.get('rule');
  const rules = useLoad(() => api.listConfigRules(), [], {
    initial: [] as ConfigRuleView[],
    enabled: canConfig,
    intervalMs: POLL_INTERVAL_MS,
  });
  const rule = opened === null ? undefined : rules.data.find((r) => r.id === opened);
  const home = { label: t('nav:nodes.configRules'), to: opened === null ? undefined : '/nodes/config-rules' };
  return (
    <Page layout="list">
      <PageHeader
        title={rule?.name ?? t('nav:nodes.configRules')}
        note={rule && <RuleLine rule={rule} />}
        trail={[
          { label: t('nav:sections.nodes') },
          home,
          ...(rule ? [{ label: rule.name }] : []),
        ]}
      />
      <LoadGate load={canConfig ? rules : { block: 'forbidden' }} permission="manage_config">
        {opened === null ? (
          <RuleList rules={rules.data} loading={rules.loading} reload={rules.reload} />
        ) : (
          <RuleNodes key={opened} id={opened} rule={rule} />
        )}
      </LoadGate>
    </Page>
  );
}

function RuleList({
  rules,
  loading,
  reload,
}: {
  rules: ConfigRuleView[];
  loading: boolean;
  reload: () => void;
}) {
  const { t } = useTranslation('nodes');
  // A rule reaches past the folders an account is restricted to, so the server refuses it a change.
  const mayWrite = useScope() === 'All';
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<ConfigRuleView | null>(null);
  const [deleting, setDeleting] = useState<ConfigRuleView | null>(null);
  const [error, setError] = useState<string | null>(null);

  const toggle = useCallback(
    (r: ConfigRuleView) => {
      setError(null);
      api
        .updateConfigRule(r.id, { ...ruleInput(r), enabled: !r.enabled })
        .then(reload)
        .catch((e: unknown) => setError(errMsg(e, t('configRules.err.save'))));
    },
    [reload, t],
  );

  const columns = useMemo<Column<ConfigRuleView>[]>(() => {
    const count = (
      key: 'violations' | 'undecided' | 'passed' | 'not_checked',
      header: string,
      width = '96px',
    ): Column<ConfigRuleView> => ({
      key,
      header,
      width,
      align: 'right',
      sortValue: (r) => r[key],
      render: (r) => <span className={r[key] === 0 ? 'muted' : undefined}>{r[key]}</span>,
    });
    const actions: Column<ConfigRuleView> = {
      key: 'actions',
      header: t('configRules.cols.actions'),
      width: rowActionsWidth(3),
      align: 'right',
      render: (r) => (
        <span className="ytable-actions">
          <OverflowMenu
            actions={[
              {
                label: t(r.enabled ? 'configRules.disable' : 'configRules.enable'),
                icon: <PowerIcon />,
                onClick: () => toggle(r),
              },
              { label: t('common:actions.edit'), icon: <EditIcon />, onClick: () => setEditing(r) },
              {
                label: t('common:actions.delete'),
                icon: <TrashIcon />,
                danger: true,
                onClick: () => setDeleting(r),
              },
            ]}
          />
        </span>
      ),
    };
    const cols: Column<ConfigRuleView>[] = [
      {
        key: 'name',
        header: t('configRules.cols.name'),
        width: '1fr',
        sortValue: (r) => r.name,
        render: (r) => <EntityName name={r.name} id={r.id} to={`/nodes/config-rules?rule=${r.id}`} />,
      },
      {
        key: 'line',
        header: t('configRules.cols.line'),
        width: '1.4fr',
        sortValue: (r) => r.line,
        render: (r) => <RuleLine rule={r} />,
      },
      count('violations', t('configRules.cols.violations'), '88px'),
      count('undecided', t('configRules.cols.undecided')),
      count('passed', t('configRules.cols.passed'), '84px'),
      count('not_checked', t('configRules.cols.notChecked'), '108px'),
      {
        key: 'notify',
        header: t('configRules.cols.notify'),
        width: '118px',
        sortValue: (r) => notifyOf(r),
        render: (r) => <NotifyBadge rule={r} />,
      },
      ...(mayWrite ? [actions] : []),
    ];
    const specs = configRuleFilters(t);
    for (const c of cols) c.filter = specs[c.key];
    return cols;
  }, [t, toggle, mayWrite]);
  const filtering = useClientFilters(columns, rules);
  const sorting = useClientSort(columns, filtering.shown);
  const closeThen = (close: () => void) => () => {
    close();
    reload();
  };

  return (
    <>
      <ListToolbar
        list={filtering}
        labels={columnLabels(columns)}
        count={{
          shown: filtering.shown.length,
          total: rules.length,
          noun: (n) => t('common:noun.rule', { count: n }),
        }}
      >
        {mayWrite && (
          <Button variant="primary" onClick={() => setAdding(true)}>
            {t('configRules.add')}
          </Button>
        )}
      </ListToolbar>
      {error && <p className="form-error">{error}</p>}
      <DataTable
        tableId="nodes.configRules"
        rows={sorting.rows}
        columns={sorting.columns}
        sort={sorting.sort}
        onSortChange={sorting.setSort}
        rowKey={(r) => r.id}
        filters={filtering.filters}
        onFiltersChange={filtering.setFilters}
        filterCounts={filtering.counts}
        loading={loading}
        empty={filtering.anyFiltered ? t('configRules.emptyMatch') : t('configRules.empty')}
      />
      {adding && <ConfigRuleModal onClose={() => setAdding(false)} onDone={closeThen(() => setAdding(false))} />}
      {editing && (
        <ConfigRuleModal
          rule={editing}
          onClose={() => setEditing(null)}
          onDone={closeThen(() => setEditing(null))}
        />
      )}
      {deleting && (
        <ConfirmDeleteModal
          title={t('configRules.deleteTitle')}
          onConfirm={() => api.deleteConfigRule(deleting.id)}
          errorFallback={t('configRules.err.delete')}
          onClose={() => setDeleting(null)}
          onDone={closeThen(() => setDeleting(null))}
        >
          <Trans
            t={t}
            i18nKey="configRules.deleteBody"
            values={{ name: deleting.name }}
            components={{ strong: <strong /> }}
          />
        </ConfirmDeleteModal>
      )}
    </>
  );
}

/** The nodes one rule is not met on. */
function RuleNodes({ id, rule }: { id: string; rule?: ConfigRuleView }) {
  const { t } = useTranslation('nodes');
  const { groups } = useEntityNames();
  const paths = useMemo(() => folderPaths(groups), [groups]);
  const found = useLoad(() => api.listConfigRuleViolations(id), [id], {
    initial: null as ConfigRuleViolations | null,
    errorFallback: t('configRules.err.violations'),
    intervalMs: POLL_INTERVAL_MS,
  });
  const { data } = found;
  const mark = rule?.line;

  const columns = useMemo<Column<ConfigRuleNode>[]>(
    () => [
      {
        key: 'node',
        header: t('configRules.cols.node'),
        width: '220px',
        render: (r) => <EntityName name={r.name} id={r.node_id} to={`${nodeHref(r.node_id)}?tab=config`} />,
      },
      {
        key: 'folder',
        header: t('configRules.folder'),
        width: '200px',
        render: (r) => <FolderCell path={r.group_id ? (paths.get(r.group_id) ?? []) : []} />,
      },
      {
        key: 'result',
        header: t('configRules.cols.result'),
        width: '130px',
        render: (r) => (
          <Badge tone={r.undecided ? 'neutral' : 'warning'}>
            {t(r.undecided ? 'configRules.cols.undecided' : 'configRules.cols.violations')}
          </Badge>
        ),
      },
      {
        key: 'lines',
        header: t('configRules.cols.lines'),
        width: '1fr',
        render: (r) =>
          r.lines.length > 0 ? (
            <ConfigLines lines={r.lines} mark={mark} />
          ) : (
            <span className="muted">{t('configRules.noLine')}</span>
          ),
      },
    ],
    [t, paths, mark],
  );

  const total = data ? data.violations + data.undecided : 0;
  return (
    <LoadGate load={found} permission="manage_config">
      {found.error && <p className="form-error">{found.error}</p>}
      {data && data.nodes.length < total && (
        <p className="muted" role="status">
          {t('configSearch.truncated', { shown: data.nodes.length })}
        </p>
      )}
      {!found.error && (
        <DataTable
          tableId="nodes.configRuleNodes"
          rows={data?.nodes ?? []}
          columns={columns}
          rowKey={(r) => r.node_id}
          autoRowHeight
          loading={found.loading}
          empty={
            <EmptyState
              text={t('configRules.noNodes')}
              action={<Link to="/nodes/config-rules">{t('nav:nodes.configRules')}</Link>}
            />
          }
        />
      )}
    </LoadGate>
  );
}
