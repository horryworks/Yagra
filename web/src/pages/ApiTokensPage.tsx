// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ API / MCP: how the API is reached (`ApiAccessCard`) and the API tokens - long-lived bearer tokens for non-browser clients — in
// particular an AI/MCP client (Claude Code/Desktop) authenticating against the read-only MCP tool
// surface (ADR-028). ManageUsers-gated. The raw token is returned once on create and never again
// (only its hash is stored, security.md/ADR-018), so the create flow reveals it in a one-time modal.
//
// Data-table standard v2: a toolbar (New + count) over the shared `DataTable`; revoke is a per-row
// OverflowMenu action with a confirm modal. Modeled on AuditPage (table) + AuthSettingsPage (modals).

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useCopy } from '../lib/useCopy';
import { useTranslation } from 'react-i18next';
import type { TFunction } from 'i18next';
import { api, ApiError } from '../services/api';
import { useAuthStore, useCan } from '../store';
import { useLoad } from '../lib/useLoad';
import { LoadGate } from '../components/ui/LoadGate';
import { ClippedText } from '../components/ui/ClippedText';
import {
  ROLES,
  TOKEN_SURFACES,
  type ApiTokenSummary,
  type CreatedApiToken,
  type NodeGroup,
  type Role,
  type TokenSurface,
  type UserSummary,
} from '../types/api';
import { scopeFromSelection, scopeLabelKey } from './userScope';
import './UsersPage.css';
import {
  canSubmit,
  daysUntilExpiry,
  DEFAULT_EXPIRY,
  EXPIRY_CHOICES,
  expiryFromChoice,
  ownerChoices,
  ownerIsScoped,
  toggleSurface,
  TOKEN_STATE_INFO,
  tokenState,
  type ExpiryChoice,
  type TokenState,
} from './tokenForm';
import { PageHeader } from '../components/ui/PageHeader';
import { Button } from '../components/ui/Button';
import { ConfirmDeleteModal } from '../components/ui/ConfirmDeleteModal';
import { Badge } from '../components/ui/Badge';
import { Modal } from '../components/ui/Modal';
import { Field, TextInput, Select, FieldError } from '../components/ui/Field';
import { CheckField, FieldGroup, Fields } from '../components/ui/FormLayout';
import { SelectAllBox } from '../components/ui/SelectAllBox';
import { Page, Stack } from '../components/ui/Page';
import { InfoPress } from '../components/ui/InfoTip';
import { EmptyState } from '../components/ui/EmptyState';
import { DataTable, type Column } from '../components/ui/DataTable';
import { sortOrDefault, sortRows, UNSORTED } from '../lib/tableSort';
import { useSortParams } from '../lib/useSortParams';
import { ListToolbar } from '../components/ui/ListToolbar';
import { columnLabels } from '../lib/listToolbar';
import { useClientFilters } from '../lib/useClientFilters';
import { DEFAULT_TOKEN_SORT, TOKEN_SORT_KEYS, tokenFilters, tokenSortValues } from './apiTokenFilters';
import { TimeCell } from '../components/ui/tableCells';
import { OverflowMenu } from '../components/ui/OverflowMenu';
import { PowerIcon, TrashIcon } from '../components/ui/icons';
import { ApiAccessCard } from './ApiAccessCard';
import './ApiTokensPage.css';
import { roleTone } from './tokenForm';
import { done } from '../lib/submitState';
import { useSubmit } from '../lib/useSubmit';
import { FormError, FormFooter } from '../components/ui/FormFooter';

/** Tone per token state. Every non-active state reads as a problem, because each one means the
 *  token is refused — and an admin looking at the list needs "this does not work" to be visible
 *  without reading the column. `Record` so a new state cannot be added without deciding this. */
const STATE_TONE: Record<TokenState, 'up' | 'neutral' | 'warning'> = {
  active: 'up',
  revoked: 'neutral',
  expired: 'warning',
  'no-owner': 'warning',
  'owner-disabled': 'warning',
};

/** Table columns. Renderers close over `t`, so the caller rebuilds them on a language switch.
 *  `actions` is `null` when the viewer isn't an admin (no row actions rendered then). A live row
 *  offers revoke and a revoked row offers delete — never both (ADR-283).
 *
 *  `now` is the caller's, not this function's: the filter specs and the status badge both derive a
 *  token's state from it, and two readings would let a row be filtered as `active` and rendered as
 *  `expired` in the same paint. */
interface RowActions {
  revoke: (row: ApiTokenSummary) => void;
  remove: (row: ApiTokenSummary) => void;
}

function tokenColumns(
  t: TFunction,
  now: Date,
  actions: RowActions | null,
): Column<ApiTokenSummary>[] {
  const filters = tokenFilters(t, now);
  const cols: Column<ApiTokenSummary>[] = [
    {
      key: 'name',
      header: t('cols.name'),
      width: '1fr',
      sortable: true,
      render: (r) => <ClippedText className="tok-name" text={r.name} />,
    },
    {
      key: 'surfaces',
      header: t('cols.surfaces'),
      width: '150px',
      render: (r) => (
        <span className="tok-surface-badges">
          {r.surfaces.map((s) => (
            <Badge key={s} tone={s === 'rest' ? 'info' : 'neutral'}>
              {t(`surface.${s}`)}
            </Badge>
          ))}
        </span>
      ),
    },
    {
      key: 'role',
      header: t('cols.role'),
      width: '120px',
      sortable: true,
      render: (r) => <Badge tone={roleTone(r.role)}>{t(`common:role.${r.role}`)}</Badge>,
    },
    {
      key: 'owner',
      header: t('cols.owner'),
      width: '160px',
      sortable: true,
      render: (r) =>
        r.owner ? (
          // The SSO note only appears for an owner that signs in through an IdP, because that is
          // the only case where going quiet ends the token. Showing it for a service account —
          // which never signs in — would read as a warning about the normal state. The name opens
          // the note when pressed (ADR-200); `title` keeps the whole name readable when the
          // column cuts it.
          <span className="tok-owner" title={r.owner}>
            {r.owner_idle_days != null ? (
              <InfoPress
                infoKey="settings-tokens:ssoIdle.info"
                values={{ days: r.owner_idle_days }}
              >
                {r.owner}
              </InfoPress>
            ) : (
              r.owner
            )}
            {r.owner_idle_days != null && <span className="tok-sso-dot" aria-hidden="true" />}
          </span>
        ) : (
          <span className="muted">{t('owner.none')}</span>
        ),
    },
    {
      key: 'scope',
      header: t('cols.scope'),
      width: '130px',
      render: (r) => {
        const { key, n } = scopeLabelKey(r.scope);
        return key === 'all' ? (
          <span className="muted">{t(`scope.${key}`, { count: n })}</span>
        ) : (
          <span>{t(`scope.${key}`, { count: n })}</span>
        );
      },
    },
    {
      key: 'status',
      header: t('cols.status'),
      width: '150px',
      sortable: true,
      render: (r) => {
        const state = tokenState(r, now);
        // A state whose badge does not say what it means opens the explanation when pressed —
        // a hover cannot be read on touch (ADR-200). `TOKEN_STATE_INFO` decides which.
        const info = TOKEN_STATE_INFO[state];
        return info ? (
          <InfoPress infoKey={info} className={`badge badge-${STATE_TONE[state]}`}>
            {t(`state.${state}`)}
          </InfoPress>
        ) : (
          <Badge tone={STATE_TONE[state]}>{t(`state.${state}`)}</Badge>
        );
      },
    },
    {
      key: 'expires',
      header: t('cols.expires'),
      width: '150px',
      sortable: true,
      render: (r) => {
        const days = daysUntilExpiry(r.expires_at, now);
        if (!r.expires_at) return <span className="muted">{t('expires.never')}</span>;
        if (days === null) return <TimeCell iso={r.expires_at} />;
        // Near the end, a countdown is what an operator can act on; a date is not.
        return days <= 14 ? (
          <span className="tok-expiring">{t('expires.in', { count: days })}</span>
        ) : (
          <TimeCell iso={r.expires_at} />
        );
      },
    },
    {
      key: 'created',
      header: t('cols.created'),
      width: '190px',
      sortable: true,
      render: (r) => <TimeCell iso={r.created_at} />,
    },
    {
      key: 'lastUsed',
      header: t('cols.lastUsed'),
      width: '190px',
      sortable: true,
      render: (r) =>
        r.last_used_at ? <TimeCell iso={r.last_used_at} /> : <span className="muted">{t('lastUsed.never')}</span>,
    },
  ];
  // Attached by key rather than written into each literal, so a column with no spec simply has no
  // filter control and a spec with no column is a visible mismatch here rather than a silent no-op.
  for (const c of cols) c.filter = filters[c.key];
  if (actions) {
    cols.push({
      key: 'actions',
      header: t('cols.actions'),
      width: '96px',
      align: 'right',
      render: (r) => (
        <OverflowMenu
          actions={[
            r.revoked_at
              ? {
                  label: t('delete.action'),
                  icon: <TrashIcon />,
                  danger: true,
                  onClick: () => actions.remove(r),
                }
              : {
                  label: t('revoke.action'),
                  icon: <PowerIcon />,
                  danger: true,
                  onClick: () => actions.revoke(r),
                },
          ]}
        />
      ),
    });
  }
  return cols;
}

/** Create a token: name, role, surfaces, expiry and owner. Scope is omitted (global/All) — the only
 *  scope either surface accepts today. On success the parent reveals the once-shown raw token.
 *
 *  The judgement (what the presets mean, which owners may be offered, when this can be submitted)
 *  lives in `tokenForm.ts` so it is unit-tested; Vitest never runs a `.tsx`. */
function CreateTokenModal({
  owners,
  onClose,
  onCreated,
}: {
  owners: UserSummary[];
  onClose: () => void;
  onCreated: (created: CreatedApiToken) => void;
}) {
  const { t } = useTranslation('settings-tokens');
  const [username, setUsername] = useState("");
  // Which account is "me" in the owner picker. Read here rather than from the auth store, which
  // holds the role but not the name.
  useEffect(() => {
    api
      .me()
      .then((m) => setUsername(m.username))
      .catch(() => setUsername(""));
  }, []);
  const [name, setName] = useState('');
  const [role, setRole] = useState<Role>('viewer');
  const [surfaces, setSurfaces] = useState<TokenSurface[]>(['mcp']);
  const [expiry, setExpiry] = useState<ExpiryChoice>(DEFAULT_EXPIRY);
  const [owner, setOwner] = useState('');
  const [groups, setGroups] = useState<NodeGroup[]>([]);
  const [scopeGroups, setScopeGroups] = useState<string[]>([]);
  const form = useSubmit({
    errorFallback: t('err.create'),
    describeError: (e) =>
      e instanceof ApiError && e.code === 'duplicate_name' ? t('err.duplicate') : null,
    onDone: onCreated,
  });
  const choices = useMemo(() => ownerChoices(owners, username ?? ''), [owners, username]);
  const ready = canSubmit(name, surfaces);
  // A token owned by a group-scoped account inherits that scope, so the picker is not offered —
  // see `ownerIsScoped`. Recomputed when the owner changes, since that is what decides it.
  const inherits = ownerIsScoped(owners, owner, username ?? '');
  const scopeLabel = scopeLabelKey(scopeFromSelection(scopeGroups));
  const scopeSummary = t(`scope.${scopeLabel.key}`, { count: scopeLabel.n });

  useEffect(() => {
    api.listNodeGroups().then(setGroups).catch(() => setGroups([]));
  }, []);

  const submit = () => {
    if (!ready) return;
    form.submit(() =>
      api
        .createApiToken({
          name: name.trim(),
          role,
          surfaces,
          expires_at: expiryFromChoice(expiry, new Date()),
          // Omitted means "me" — the server defaults the owner to the caller.
          owner_user_id: owner || undefined,
          // Omitted when the owner is scoped: the token inherits, and sending anything else is a
          // `400`. Otherwise an empty selection means the whole fleet, never an empty group set.
          scope: inherits ? undefined : scopeFromSelection(scopeGroups),
        })
        .then((created) => done(created)),
    );
  };

  return (
    <Modal
      title={t('add.title')}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={submit}
          submitLabel={t('common:actions.save')}
          canSubmit={ready}
        />
      }
    >
      <Fields>
        <Field label={t('field.name')}>
          <TextInput
            value={name}
            placeholder={t('field.namePlaceholder')}
            onChange={(e) => setName(e.target.value)}
            autoFocus
          />
        </Field>
        <FieldGroup label={t('field.surfaces')}>
          <Stack gap={8}>
            {TOKEN_SURFACES.map((s) => (
              <CheckField
                key={s}
                checked={surfaces.includes(s)}
                onChange={() => setSurfaces(toggleSurface(surfaces, s, TOKEN_SURFACES))}
                label={t(`surface.${s}`)}
                detail={t(`surfaceHint.${s}`)}
              />
            ))}
          </Stack>
          {!surfaces.length && <FieldError>{t('err.noSurface')}</FieldError>}
        </FieldGroup>
        <Field label={t('field.role')}>
          <Select value={role} onChange={(e) => setRole(e.target.value as Role)}>
            {ROLES.map((r) => (
              <option key={r} value={r}>
                {t(`common:role.${r}`)}
              </option>
            ))}
          </Select>
        </Field>
        {/* Service accounts are listed first (`ownerChoices`): that order is the recommendation an
            unattended token should belong to a machine identity. */}
        <Field
          label={t('field.owner.label')}
          htmlFor="tok-owner"
          infoKey="settings-tokens:field.owner.info"
        >
          <Select id="tok-owner" value={owner} onChange={(e) => setOwner(e.target.value)}>
            {choices.map((u) => (
              <option key={u.id} value={u.username === username ? '' : u.id}>
                {u.username === username
                  ? t('field.ownerSelf', { username: u.username })
                  : u.username}
              </option>
            ))}
          </Select>
        </Field>
        {inherits ? (
          // Not a picker: a token owned by a scoped account inherits that account's scope, and the
          // API refuses any other value (`400 owner_is_scoped`). A read-only field saying so beats
          // a control whose every setting is rejected.
          <Field label={t('field.scope')}>
            <TextInput id="tok-scope" readOnly value={t('field.scopeSameAsOwner')} />
          </Field>
        ) : (
          // A label over a set of boxes, not over one control - a `FieldGroup`.
          <FieldGroup label={t('field.scope')}>
            {groups.length > 0 && (
              <div className="users-scope-list">
                {/* Every folder, or none (ADR-256 decision 10). None ticked means the whole
                    fleet, which the line under the list says. */}
                <SelectAllBox
                  visibleKeys={groups.map((g) => g.id)}
                  selected={new Set(scopeGroups)}
                  onChange={(next) => setScopeGroups(groups.map((g) => g.id).filter((id) => next.has(id)))}
                  className="users-scope-row users-scope-head"
                >
                  <span className="users-scope-name">{t('common:select.all')}</span>
                </SelectAllBox>
                {groups.map((g) => (
                  <label key={g.id} className="users-scope-row">
                    <input
                      type="checkbox"
                      checked={scopeGroups.includes(g.id)}
                      onChange={(e) =>
                        setScopeGroups((prev) =>
                          e.target.checked ? [...prev, g.id] : prev.filter((x) => x !== g.id),
                        )
                      }
                    />
                    <span className="users-scope-name">{g.name}</span>
                  </label>
                ))}
              </div>
            )}
            {/* What the ticks add up to, in the list's own words: nothing ticked is the whole
                fleet, which the box alone does not say. With no folder to tick, it is all there
                is. */}
            <p className="form-status">{groups.length === 0 ? t('scope.all') : scopeSummary}</p>
          </FieldGroup>
        )}
        <Field label={t('field.expiry')}>
          <Select value={expiry} onChange={(e) => setExpiry(e.target.value as ExpiryChoice)}>
            {EXPIRY_CHOICES.map((c) => (
              <option key={c} value={c}>
                {t(`expiry.${c}`)}
              </option>
            ))}
          </Select>
        </Field>
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

/** Reveal the raw token exactly once, with copy + a ready-to-paste MCP client command. */
function RevealTokenModal({ created, onClose }: { created: CreatedApiToken; onClose: () => void }) {
  const { t } = useTranslation('settings-tokens');
  const { copied, copy } = useCopy();
  const origin = typeof window !== 'undefined' ? window.location.origin : 'https://yagra.example';
  const command = `claude mcp add --transport http yagra ${origin}/mcp --header "Authorization: Bearer ${created.token}"`;

  return (
    <Modal
      title={t('token.title')}
      resizeId="apiToken"
      size="wide"
      onClose={onClose}
      footer={
        <Button variant="primary" onClick={onClose}>
          {t('token.done')}
        </Button>
      }
    >
      <p className="modal-confirm-text">{t('token.intro')}</p>
      <Fields>
        <Field label={t('token.label')}>
          <div className="tok-copyrow">
            <code className="tok-token mono">{created.token}</code>
            <Button variant="outline" onClick={() => copy(created.token)}>
              {copied ? t('common:copy.copied') : t('token.copy')}
            </Button>
          </div>
        </Field>
        <Field label={t('token.usageHint')}>
          <code className="tok-cmd mono">{command}</code>
        </Field>
      </Fields>
    </Modal>
  );
}

/** Confirm + revoke a token. */
function RevokeTokenModal({
  token,
  onClose,
  onDone,
}: {
  token: ApiTokenSummary;
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('settings-tokens');
  return (
    <ConfirmDeleteModal
      title={t('revoke.title')}
      confirmLabel={t('revoke.action')}
      onConfirm={() => api.revokeApiToken(token.id)}
      errorFallback={t('err.revoke')}
      onClose={onClose}
      onDone={onDone}
    >
      {t('revoke.confirm', { name: token.name })}
    </ConfirmDeleteModal>
  );
}

/** Confirm + delete a revoked token's record (ADR-283). */
function DeleteTokenModal({
  token,
  onClose,
  onDone,
}: {
  token: ApiTokenSummary;
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('settings-tokens');
  return (
    <ConfirmDeleteModal
      title={t('delete.title')}
      confirmLabel={t('delete.action')}
      onConfirm={() => api.deleteRevokedApiToken(token.id)}
      errorFallback={t('err.delete')}
      onClose={onClose}
      onDone={onDone}
    >
      {t('delete.confirm', { name: token.name })}
    </ConfirmDeleteModal>
  );
}

export function ApiTokensPage() {
  const { t } = useTranslation('settings-tokens');
  const authed = useAuthStore((s) => s.authed);
  const canUsers = useCan('manage_users');
  const canSystem = useCan('manage_system');
  const [adding, setAdding] = useState(false);
  const [created, setCreated] = useState<CreatedApiToken | null>(null);
  const [revoking, setRevoking] = useState<ApiTokenSummary | null>(null);
  const [deleting, setDeleting] = useState<ApiTokenSummary | null>(null);
  const tokens = useLoad(() => api.listApiTokens(), [], {
    initial: [] as ApiTokenSummary[],
    enabled: authed,
    errorFallback: t('err.load'),
  });
  const { data: rows, loading, error, reload: tokensReload } = tokens;
  // Owner candidates for the create dialog. Same ManageUsers gate as this page, so a caller who
  // can see the tokens can see the accounts; a failure just leaves the picker with the caller
  // themselves, which is the pre-service-account behaviour and still correct.
  const { data: users, reload: ownersReload } = useLoad(() => api.listUsers(), [], {
    initial: [] as UserSummary[],
    enabled: authed,
  });
  // The table sorts in the browser, and legitimately: every token is here. `DataTable` renders the
  // header affordance and reports the click — it never reorders `rows` itself, so a keyset-paged
  // screen cannot accidentally sort a prefix and present it as the order (`lib/tableSort.ts`).
  // In the URL (ADR-153), so a reload keeps the order. The sortable keys are the ones the sort
  // values name — a key nothing can sort on reads as the default.
  const [sort, setSort] = useSortParams(TOKEN_SORT_KEYS, UNSORTED);
  // One clock reading, shared by the filter specs, the sort and the status badge — see
  // `tokenColumns`. Re-read only when the rows are replaced, so a relative window ("used in the
  // last 24 hours") does not creep forward while the operator reads the screen. Same shape as
  // `useFilterParams`'s pinned `nowMs`, and a ref rather than `useMemo` because a memo keyed on
  // `rows` is a cache the runtime may drop, not a guarantee.
  const clock = useRef<{ rows: unknown; at: Date } | null>(null);
  if (!clock.current || clock.current.rows !== rows) clock.current = { rows, at: new Date() };
  const now = clock.current.at;

  const load = useCallback(() => {
    tokensReload();
    ownersReload();
  }, [tokensReload, ownersReload]);

  const columns = useMemo(
    () => tokenColumns(t, now, canUsers ? { revoke: setRevoking, remove: setDeleting } : null),
    [t, now, canUsers],
  );
  // URL-backed: one table on this route, so the column keys are free and a filtered view can be
  // sent to someone. Counts are exact and free here — every token is already in the browser.
  const filtering = useClientFilters(columns, rows);
  const { filters, setFilters, shown: matched, counts, anyFiltered } = filtering;
  const shown = useMemo(
    // Unsorted shows the newest first, with no header marked (ADR-228 Inc.3).
    () => sortRows(matched, sortOrDefault(sort, DEFAULT_TOKEN_SORT), tokenSortValues(now)),
    [matched, sort, now],
  );

  return (
    <Page layout="list">
      <PageHeader
        title={t('nav:settings.apiTokens')}
        trail={[{ label: t('nav:sections.settings') }, { label: t('nav:settings.apiTokens') }]}
      />

      {canSystem && <ApiAccessCard />}

      <LoadGate
        signedIn={authed}
        load={tokens}
        unavailable={t('unavailable')}
        permission="manage_users"
      >
        <ListToolbar
          list={filtering}
          labels={columnLabels(columns)}
          count={{
            shown: shown.length,
            total: rows.length,
            noun: (n) => t('count', { count: n }),
          }}
        >
          {canUsers && (
            <Button variant="primary" onClick={() => setAdding(true)}>
              + {t('add.button')}
            </Button>
          )}
        </ListToolbar>

        {error && <p className="form-error">{error}</p>}

        <DataTable
          tableId="settings.apiTokens"
          rows={shown}
          columns={columns}
          sort={sort}
          onSortChange={setSort}
          filters={filters}
          onFiltersChange={setFilters}
          filterCounts={counts}
          rowKey={(r) => r.id}
          loading={loading}
          empty={
            anyFiltered ? (
              t('common:filter.noMatch')
            ) : (
              <EmptyState
                text={t('empty')}
                action={
                  canUsers && (
                    <Button type="button" variant="primary" onClick={() => setAdding(true)}>
                      + {t('add.button')}
                    </Button>
                  )
                }
              />
            )
          }
        />
      </LoadGate>

      {adding && (
        <CreateTokenModal
          owners={users}
          onClose={() => setAdding(false)}
          onCreated={(c) => {
            setAdding(false);
            setCreated(c);
            load();
          }}
        />
      )}
      {created && <RevealTokenModal created={created} onClose={() => setCreated(null)} />}
      {revoking && (
        <RevokeTokenModal
          token={revoking}
          onClose={() => setRevoking(null)}
          onDone={() => {
            setRevoking(null);
            load();
          }}
        />
      )}
      {deleting && (
        <DeleteTokenModal
          token={deleting}
          onClose={() => setDeleting(null)}
          onDone={() => {
            setDeleting(null);
            load();
          }}
        />
      )}
    </Page>
  );
}
