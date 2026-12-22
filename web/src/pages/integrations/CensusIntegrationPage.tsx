// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Integrations ▸ Yagra Census (ADR-286 Inc.1). Register a Census, test it, and pull its
// place tree and the IP ranges at each site into the folder tree. Read-only toward Census.
//
// Laid out as `NetboxIntegrationPage` is, and wearing its row styles: the two integrations do the
// same job, so they read the same. What differs is in the form — the token is optional, and the
// folder depth is a setting whose shallower save removes folders, so that save is confirmed with
// the counts the core gives (`censusDepthPreview`).

import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router-dom';
import { api, errMsg } from '../../services/api';
import { useCan } from '../../store';
import {
  CENSUS_FOLDER_DEPTHS,
  type CensusDepthRemoval,
  type CensusFolderDepth,
  type CensusServer,
  type CensusTestResult,
} from '../../types/api';
import { PageHeader } from '../../components/ui/PageHeader';
import { Page, Stack } from '../../components/ui/Page';
import { Card } from '../../components/ui/Card';
import { CheckField, Fields } from '../../components/ui/FormLayout';
import { Callout } from '../../components/ui/Section';
import { Button } from '../../components/ui/Button';
import { Modal } from '../../components/ui/Modal';
import { Field, TextInput, TextArea, Select } from '../../components/ui/Field';
import { ConfirmDeleteModal } from '../../components/ui/ConfirmDeleteModal';
import { EmptyState } from '../../components/ui/EmptyState';
import { SecretInput } from '../../components/ui/SecretInput';
import { secretToSend } from '../../components/ui/secretField';
import { useLoad } from '../../lib/useLoad';
import { formatTimestamp } from '../../lib/format';
import { LoadGate } from '../../components/ui/LoadGate';
import { anySyncInProgress, syncProgress, syncSummary } from './netboxStatus';
import { useSyncWatch } from './useSyncWatch';
import { addressChangeNeedsToken } from './netboxBaseUrl';
import { baseUrlRefused, pemIsPrivateKey } from './netboxForm';
import { currentServer, isShallower } from './censusStatus';
import { done, step } from '../../lib/submitState';
import { useSubmit } from '../../lib/useSubmit';
import { FormError, FormFooter } from '../../components/ui/FormFooter';
import { NETBOX_MISSING_HREF } from '../inventoryFilters';
import './NetboxIntegrationPage.css';

/** The form behind both add and edit. */
function ServerModal({
  existing,
  onClose,
  onSaved,
}: {
  existing: CensusServer | null;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useTranslation('system');
  const [name, setName] = useState(existing?.name ?? '');
  const [baseUrl, setBaseUrl] = useState(existing?.base_url ?? '');
  // Never prefilled: the API never returns the token. Empty on an edit keeps the sealed one.
  const [token, setToken] = useState('');
  const [removeToken, setRemoveToken] = useState(false);
  const [caPem, setCaPem] = useState(existing?.ca_cert_pem ?? '');
  const [intervalSecs, setIntervalSecs] = useState(String(existing?.sync_interval_secs ?? 3600));
  const [depth, setDepth] = useState<CensusFolderDepth>(existing?.folder_depth ?? 'site');
  const [codePrefix, setCodePrefix] = useState(existing?.site_code_prefix ?? false);
  const [probe, setProbe] = useState<CensusTestResult | null>(null);
  // Set when a shallower save would remove folders: the confirmation shows these counts.
  const [removal, setRemoval] = useState<CensusDepthRemoval | null>(null);
  const form = useSubmit({ errorFallback: t('census.err.save'), onDone: onSaved });

  const urlRefused = baseUrlRefused(baseUrl);
  const caIsKey = pemIsPrivateKey(caPem);
  const formOk = !urlRefused && !caIsKey;
  // The probe sends only what is typed here, never the stored token. Without one, a Census that has
  // a token stored would answer "needs an API token" about a connection that works.
  const canTest =
    formOk &&
    baseUrl.trim() !== '' &&
    !(existing?.has_token === true && !removeToken && token.trim() === '');
  // A stored token never goes to a new address (ADR-178 decision 3) unless it is dropped.
  const tokenNeeded =
    existing !== null &&
    existing.has_token &&
    !removeToken &&
    addressChangeNeedsToken(existing.base_url, baseUrl);

  const test = () => {
    setProbe(null);
    form.submit(
      () =>
        api
          .testCensusConnection({
            base_url: baseUrl.trim(),
            token: token.trim() === '' ? null : token.trim(),
            ca_cert_pem: caPem.trim() === '' ? null : caPem,
          })
          .then((r) => {
            setProbe(r);
            return step();
          }),
      t('census.err.test'),
    );
  };

  const send = () => {
    const secs = Number(intervalSecs);
    const ca = caPem.trim() === '' ? null : caPem;
    const typed = secretToSend(token);
    return existing
      ? api
          .updateCensusServer(existing.id, {
            name: name.trim(),
            base_url: baseUrl.trim(),
            ...(typed === undefined ? {} : { token: typed }),
            remove_token: removeToken && typed === undefined,
            ca_cert_pem: ca,
            enabled: existing.enabled,
            sync_interval_secs: secs,
            folder_depth: depth,
            site_code_prefix: codePrefix,
          })
          .then(() => undefined)
      : api
          .createCensusServer({
            name: name.trim(),
            base_url: baseUrl.trim(),
            token: token.trim() === '' ? null : token.trim(),
            ca_cert_pem: ca,
            sync_interval_secs: secs,
            folder_depth: depth,
            site_code_prefix: codePrefix,
          })
          .then(() => undefined);
  };

  // A shallower depth removes folders, so the save asks first — with the core's own count. Nothing
  // to remove, nothing to ask. Compared with the depth stored **now**: the one this form opened with
  // may be older than a deeper one somebody else has saved since.
  const save = () => {
    if (!existing) {
      form.submit(() => send().then(() => done()));
      return;
    }
    form.submit(async () => {
      const stored = await storedServer(existing);
      if (isShallower(stored.folder_depth, depth)) {
        const r = await api.censusDepthPreview(existing.id, depth);
        if (r.folders > 0) {
          setRemoval(r);
          return step();
        }
      }
      await send();
      return done();
    });
  };

  const probeLine = () => {
    if (!probe) return null;
    if (!probe.reachable) return <p className="netbox-probe bad">{t('census.test.unreachable')}</p>;
    if (!probe.authenticated) return <p className="netbox-probe bad">{t('census.test.needsToken')}</p>;
    return <p className="netbox-probe ok">{t('census.test.ok', { version: probe.version ?? '?' })}</p>;
  };

  if (removal) {
    return (
      <ConfirmDeleteModal
        title={t('census.depth.confirmTitle')}
        confirmLabel={t('census.depth.confirm')}
        onConfirm={send}
        errorFallback={t('census.err.save')}
        onClose={() => setRemoval(null)}
        onDone={onSaved}
      >
        {t('census.depth.confirmBody', {
          folders: removal.folders,
          nodes: removal.nodes,
          count: removal.nodes,
        })}
      </ConfirmDeleteModal>
    );
  }

  return (
    <Modal
      title={existing ? t('census.form.editTitle') : t('census.form.addTitle')}
      resizeId="censusIntegration"
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={save}
          submitLabel={t('common:actions.save')}
          canSubmit={
            formOk && name.trim() !== '' && baseUrl.trim() !== '' && !(tokenNeeded && token.trim() === '')
          }
          extra={
            <Button type="button" onClick={test} disabled={form.busy || !canTest}>
              {t('census.form.test')}
            </Button>
          }
        />
      }
    >
      <Fields>
        <Field label={t('census.form.name')}>
          <TextInput value={name} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field label={t('census.form.baseUrl')} error={urlRefused ? t('census.form.baseUrlRefused') : null}>
          <TextInput
            value={baseUrl}
            placeholder="https://census.example.com"
            onChange={(e) => setBaseUrl(e.target.value)}
          />
        </Field>
        <Field label={t('census.form.token')} htmlFor="census-token">
          {!removeToken && (
            <SecretInput
              id="census-token"
              stored={existing?.has_token === true}
              mustReplace={tokenNeeded}
              value={token}
              onChange={setToken}
            />
          )}
          {existing?.has_token && (
            <CheckField
              checked={removeToken}
              onChange={(v) => {
                setRemoveToken(v);
                // "Send no token" and a typed one contradict each other; the box goes away too.
                if (v) setToken('');
              }}
              label={t('census.form.removeToken')}
            />
          )}
          {tokenNeeded && <Callout tone="warning">{t('census.form.tokenNewAddressHint')}</Callout>}
        </Field>
        <Field label={t('census.form.caCert')} error={caIsKey ? t('census.form.caCertIsKey') : null}>
          <TextArea
            className="mono"
            rows={4}
            value={caPem}
            placeholder="-----BEGIN CERTIFICATE-----"
            onChange={(e) => setCaPem(e.target.value)}
          />
        </Field>
        <Field label={t('census.form.depth')} htmlFor="census-depth">
          <Select
            id="census-depth"
            value={depth}
            onChange={(e) => setDepth(CENSUS_FOLDER_DEPTHS.find((d) => d === e.target.value) ?? 'site')}
          >
            {CENSUS_FOLDER_DEPTHS.map((d) => (
              <option key={d} value={d}>
                {t(`census.depth.${d}`)}
              </option>
            ))}
          </Select>
        </Field>
        <CheckField
          checked={codePrefix}
          onChange={(v) => setCodePrefix(v)}
          label={t('census.form.siteCodePrefix')}
        />
        <Field label={t('census.form.interval')}>
          <TextInput
            type="number"
            min={60}
            max={86400}
            value={intervalSecs}
            onChange={(e) => setIntervalSecs(e.target.value)}
          />
        </Field>
        {probeLine()}
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

/** `loaded` as the core has it now, for a write that must not send back a stale folder depth. A
 *  server that has gone is returned as loaded: the write that follows answers 404 and says so. */
const storedServer = async (loaded: CensusServer): Promise<CensusServer> =>
  currentServer(await api.listCensusServers(), loaded);

/** One server's row. */
function ServerRow({
  server,
  canConfig,
  onEdit,
  onDelete,
  onSynced,
}: {
  server: CensusServer;
  canConfig: boolean;
  onEdit: () => void;
  onDelete: () => void;
  onSynced: () => void;
}) {
  const { t } = useTranslation('system');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const summary = syncSummary(server);
  const progress = syncProgress(server);

  const sync = () => {
    setBusy(true);
    setError(null);
    api
      .syncCensusServer(server.id)
      .then(onSynced)
      .catch((e: unknown) => setError(errMsg(e, t('census.err.sync'))))
      .finally(() => setBusy(false));
  };

  const toggle = () => {
    setError(null);
    storedServer(server)
      .then((now) =>
        api.updateCensusServer(server.id, {
          name: now.name,
          base_url: now.base_url,
          enabled: !server.enabled,
          sync_interval_secs: now.sync_interval_secs,
          // 🚨 Resent: a full-document PUT, and an omitted depth would be Site — removing folders.
          // Read just before, because the depth this page loaded removes them too when somebody
          // has saved a deeper one since.
          folder_depth: now.folder_depth,
          site_code_prefix: now.site_code_prefix,
        }),
      )
      .then(onSynced)
      .catch((e: unknown) => setError(errMsg(e, t('census.err.toggle'))));
  };

  return (
    <div className="netbox-row">
      <div className="netbox-row-main">
        <span className="netbox-row-name">{server.name}</span>
        <span className="netbox-row-url">{server.base_url}</span>
        <span className="netbox-row-version">
          {t('census.row.depth', { depth: t(`census.depth.${server.folder_depth}`) })}
        </span>
      </div>

      <div className="netbox-row-sync">
        {server.blocked_by_netbox ? (
          // A state of the integration, with where it is decided (ui-conventions: one state line).
          <span className="netbox-failed">
            {t('census.sync.blockedByNetbox')}{' '}
            <Link to="/settings/integrations/netbox">{t('netbox.name')}</Link>
          </span>
        ) : (
          <>
            {progress.kind === 'queued' && <span className="muted">{t('netbox.sync.requested')}</span>}
            {progress.kind === 'running' && <span className="muted">{t('netbox.sync.running')}</span>}
            {summary.kind === 'never' && <span className="muted">{t('netbox.sync.never')}</span>}
            {summary.kind === 'ok' && (
              <>
                <span>
                  {t('census.sync.ok', {
                    at: formatTimestamp(Date.parse(summary.at)),
                    count: server.last_sync_sites ?? 0,
                  })}
                </span>
                {summary.missing > 0 && (
                  <Link className="netbox-missing" to={NETBOX_MISSING_HREF}>
                    {t('census.sync.missing', { count: summary.missing })}
                  </Link>
                )}
              </>
            )}
            {summary.kind === 'failed' && (
              <span className="netbox-failed" title={summary.error ?? undefined}>
                {t('netbox.sync.failed')}
                {summary.error ? `: ${summary.error}` : ''}
              </span>
            )}
          </>
        )}
        {error && <span className="netbox-failed">{error}</span>}
      </div>

      {canConfig && (
        <div className="netbox-row-actions">
          <CheckField
            checked={server.enabled}
            onChange={toggle}
            label={server.enabled ? t('netbox.row.enabled') : t('netbox.row.paused')}
          />
          {/* Not drawn while paused or blocked: the endpoint refuses both (409). */}
          {server.enabled && !server.blocked_by_netbox && (
            <Button onClick={sync} disabled={busy || progress.kind !== 'none'}>
              {t('netbox.row.syncNow')}
            </Button>
          )}
          <Button onClick={onEdit}>{t('common:actions.edit')}</Button>
          <Button onClick={onDelete}>{t('common:actions.delete')}</Button>
        </div>
      )}
    </div>
  );
}

export function CensusIntegrationPage() {
  const { t } = useTranslation('system');
  const canConfig = useCan('manage_config');
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<CensusServer | null>(null);
  const [deleting, setDeleting] = useState<CensusServer | null>(null);

  const list = useLoad(() => api.listCensusServers(), [], {
    initial: [] as CensusServer[],
    onConfigChange: true,
  });
  const { data: servers, reload: load } = list;
  useSyncWatch(anySyncInProgress(servers), load, load);

  const content = useMemo(
    () => (
      <LoadGate load={list}>
        <Card
          title={t('census.servers.title')}
          actions={
            canConfig ? (
              <Button variant="primary" onClick={() => setAdding(true)}>
                {t('census.servers.add')}
              </Button>
            ) : undefined
          }
        >
          {servers.length === 0 ? (
            <EmptyState
              text={t('census.servers.empty')}
              action={
                canConfig ? (
                  <Button type="button" variant="primary" onClick={() => setAdding(true)}>
                    {t('census.servers.add')}
                  </Button>
                ) : undefined
              }
            />
          ) : (
            <Stack gap={12}>
              {servers.map((s) => (
                <ServerRow
                  key={s.id}
                  server={s}
                  canConfig={canConfig}
                  onEdit={() => setEditing(s)}
                  onDelete={() => setDeleting(s)}
                  onSynced={load}
                />
              ))}
            </Stack>
          )}
        </Card>
      </LoadGate>
    ),
    [list, servers, canConfig, load, t],
  );

  return (
    <Page layout="sections">
      <PageHeader
        title={t('census.name')}
        writePermission="manage_config"
        trail={[
          { label: t('nav:sections.settings') },
          { label: t('nav:settings.integrations'), to: '/settings/integrations' },
          { label: t('census.name') },
        ]}
        note={t('census.note')}
      />
      {content}

      {adding && (
        <ServerModal
          existing={null}
          onClose={() => setAdding(false)}
          onSaved={() => {
            setAdding(false);
            load();
          }}
        />
      )}
      {editing && (
        <ServerModal
          existing={editing}
          onClose={() => setEditing(null)}
          onSaved={() => {
            setEditing(null);
            load();
          }}
        />
      )}
      {deleting && (
        <ConfirmDeleteModal
          title={t('census.delete.title')}
          onConfirm={() => api.deleteCensusServer(deleting.id)}
          errorFallback={t('census.err.delete')}
          onClose={() => setDeleting(null)}
          onDone={() => {
            setDeleting(null);
            load();
          }}
        >
          {t('census.delete.body', { name: deleting.name })}
        </ConfirmDeleteModal>
      )}
    </Page>
  );
}
