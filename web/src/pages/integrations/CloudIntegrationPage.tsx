// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Integrations ▸ <a cloud service> (ADR-299): the organizations Yagra reads from it. The
// service is the path's segment, so Juniper Mist and whatever follows it share this page. Read-only
// toward the service.
//
// Laid out as the Meraki page is, and wearing its styles. What an organization holds is on its own
// page (`CloudOrgPage`).

import { useCallback, useMemo, useState } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { Link, Navigate, useNavigate, useParams } from 'react-router-dom';
import { api, errMsg } from '../../services/api';
import { useCan } from '../../store';
import type {
  CloudOrg,
  CloudOrgOption,
  CloudProvider,
  CloudProviderInfo,
  CredentialSummary,
} from '../../types/api';
import { PageHeader } from '../../components/ui/PageHeader';
import { Card } from '../../components/ui/Card';
import { Button } from '../../components/ui/Button';
import { Modal } from '../../components/ui/Modal';
import { ConfirmDeleteModal } from '../../components/ui/ConfirmDeleteModal';
import { Field, Select, TextInput } from '../../components/ui/Field';
import { CheckList } from '../../components/ui/CheckList';
import { ChoiceGroup, Fields } from '../../components/ui/FormLayout';
import { Inline, Page, Stack } from '../../components/ui/Page';
import { ItemList, ItemRow } from '../../components/ui/Section';
import { EmptyState } from '../../components/ui/EmptyState';
import { SecretInput } from '../../components/ui/SecretInput';
import { FormError, FormFooter } from '../../components/ui/FormFooter';
import { LoadGate } from '../../components/ui/LoadGate';
import { useLoad } from '../../lib/useLoad';
import { useSubmit } from '../../lib/useSubmit';
import { done, step } from '../../lib/submitState';
import { useSyncWatch } from './useSyncWatch';
import { allAlreadyAdded, keyNameFor, selectableOrgIds } from './merakiAddOrg';
import {
  CLOUD_INTERVAL_MAX,
  CLOUD_INTERVAL_MIN,
  addOrgStep,
  cloudOrgPath,
  cloudProviderOf,
  cloudSyncPending,
  parseCloudInterval,
  savedTokenId,
  savedTokens,
  tokenFields,
} from './cloudOrgs';
import { CloudSyncButton, CloudSyncStatus } from './CloudSyncStatus';
import { useCloudSync } from './useCloudSync';
import './MerakiIntegrationPage.css';

/** Region and token first; then the organizations the token names, or the box for an id when it
 *  names none. */
function AddOrgModal({
  provider,
  info,
  saved,
  onClose,
  onSaved,
}: {
  provider: CloudProvider;
  info: CloudProviderInfo;
  saved: CredentialSummary[];
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useTranslation('system');
  const service = t(`cloud.provider.${provider}`);
  const [host, setHost] = useState(info.regions[0]?.host ?? '');
  const [source, setSource] = useState<'typed' | 'saved'>('typed');
  const [token, setToken] = useState('');
  const [picked, setPicked] = useState('');
  const credentialId = savedTokenId(picked, saved);
  const [orgId, setOrgId] = useState('');
  const [found, setFound] = useState<CloudOrgOption[] | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const form = useSubmit({
    errorFallback: t('cloud.err.add'),
    onDone: () => {
      onSaved();
      onClose();
    },
  });
  const key = tokenFields(source, token, credentialId);
  const at = addOrgStep(found);

  const find = () => {
    if (!key) return;
    const named = at === 'orgId' ? { org_id: orgId.trim() } : {};
    form.submit(
      () =>
        api.discoverCloudOrgs({ provider, api_host: host, ...key, ...named }).then((list) => {
          setFound(list);
          setSelected(new Set(selectableOrgIds(list)));
          return step();
        }),
      t('cloud.err.discover', { service }),
    );
  };

  const add = () => {
    if (!key) return;
    form.submit(() =>
      api
        .createCloudOrgs({ provider, api_host: host, ...key, org_ids: [...selected] })
        .then(() => done()),
    );
  };

  const choosing = at === 'choose';
  return (
    <Modal
      title={t('cloud.add.title')}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={choosing ? add : find}
          submitLabel={
            choosing ? t('meraki.addOrg.add', { count: selected.size }) : t('meraki.addOrg.find')
          }
          canSubmit={
            choosing ? selected.size > 0 : key !== null && (at === 'token' || orgId.trim() !== '')
          }
        />
      }
    >
      {at === 'token' && (
        <Fields>
          <Field label={t('meraki.addOrg.region')}>
            <Select value={host} onChange={(e) => setHost(e.target.value)}>
              {info.regions.map((r) => (
                <option key={r.host} value={r.host}>
                  {r.name} ({r.host})
                </option>
              ))}
            </Select>
          </Field>
          {saved.length > 0 && (
            <ChoiceGroup<'typed' | 'saved'>
              name="cloud-token-source"
              value={source}
              onChange={setSource}
              label={t('cloud.add.token')}
              options={[
                { value: 'typed', label: t('cloud.add.typed') },
                { value: 'saved', label: t('cloud.add.saved') },
              ]}
            />
          )}
          {source === 'saved' ? (
            <Field label={t('cloud.add.savedToken')}>
              <Select value={credentialId} onChange={(e) => setPicked(e.target.value)}>
                {saved.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name}
                  </option>
                ))}
              </Select>
            </Field>
          ) : (
            <Field label={t('cloud.add.token')} htmlFor="cloud-token">
              <SecretInput
                id="cloud-token"
                stored={false}
                placeholder={t(`cloud.tokenHint.${provider}`)}
                value={token}
                onChange={setToken}
                autoFocus
              />
            </Field>
          )}
          <FormError form={form} />
        </Fields>
      )}
      {at === 'orgId' && (
        <Fields>
          <p className="muted">{t('cloud.add.noneListed')}</p>
          <Field label={t('cloud.add.orgId')}>
            <TextInput
              className="mono"
              value={orgId}
              placeholder="00000000-0000-0000-0000-000000000000"
              onChange={(e) => setOrgId(e.target.value)}
            />
          </Field>
          <FormError form={form} />
        </Fields>
      )}
      {choosing && found && (
        <>
          {allAlreadyAdded(found) && <p className="muted">{t('cloud.add.allAdded')}</p>}
          <CheckList
            items={found.map((o) => ({
              key: o.id,
              label: o.name || o.id,
              detail: o.id,
              blocked: o.already_added ? t('meraki.addOrg.alreadyAdded') : undefined,
            }))}
            selected={selected}
            onChange={setSelected}
          />
          <FormError form={form} />
        </>
      )}
    </Modal>
  );
}

function IntervalModal({
  org,
  onClose,
  onSaved,
}: {
  org: CloudOrg;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useTranslation('system');
  const [text, setText] = useState(String(org.interval_secs));
  const secs = parseCloudInterval(text);
  const form = useSubmit({
    errorFallback: t('cloud.err.update'),
    onDone: () => {
      onSaved();
      onClose();
    },
  });
  return (
    <Modal
      title={t('cloud.interval.title', { name: org.name })}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={() => {
            if (secs === null) return;
            form.submit(() =>
              api
                .updateCloudOrg(org.id, { enabled: org.enabled, interval_secs: secs })
                .then(() => done()),
            );
          }}
          submitLabel={t('common:actions.save')}
          canSubmit={secs !== null}
        />
      }
    >
      <Fields>
        <Field
          label={t('cloud.interval.label')}
          error={
            secs === null
              ? t('cloud.interval.invalid', { min: CLOUD_INTERVAL_MIN, max: CLOUD_INTERVAL_MAX })
              : null
          }
        >
          <TextInput
            type="number"
            min={CLOUD_INTERVAL_MIN}
            max={CLOUD_INTERVAL_MAX}
            value={text}
            onChange={(e) => setText(e.target.value)}
            suffix={t('cloud.interval.unit')}
          />
        </Field>
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

function OrgRow({
  org,
  creds,
  canConfig,
  onChanged,
  onInterval,
  onToggle,
  onDelete,
}: {
  org: CloudOrg;
  /** `null` when this caller may not read credentials. */
  creds: CredentialSummary[] | null;
  canConfig: boolean;
  onChanged: () => void;
  onInterval: () => void;
  onToggle: () => void;
  onDelete: () => void;
}) {
  const { t } = useTranslation('system');
  const navigate = useNavigate();
  const sync = useCloudSync(org.id, onChanged);
  const tokenName = keyNameFor(org, creds);
  return (
    <ItemRow
      title={
        <Link className="meraki-org-name" to={cloudOrgPath(org)}>
          {org.name}
        </Link>
      }
      detail={
        <Inline gap={12} align="baseline">
          <span className="meraki-org-id mono">{org.org_id}</span>
          <span className={`meraki-org-state ${org.enabled ? 'on' : 'off'}`}>
            {org.enabled ? t('meraki.orgs.stateEnabled') : t('meraki.orgs.statePaused')}
          </span>
          {tokenName !== null && <span>{t('cloud.orgs.token', { name: tokenName })}</span>}
        </Inline>
      }
    >
      <Stack gap={8}>
        <CloudSyncStatus org={org} error={sync.error} />
        <Inline gap={6}>
          {canConfig && org.enabled && <CloudSyncButton org={org} sync={sync} />}
          <Button variant="outline" onClick={() => navigate(cloudOrgPath(org))}>
            {t('meraki.org.devices')}
          </Button>
          {canConfig && (
            <>
              <Button variant="outline" onClick={onInterval}>
                {t('cloud.interval.button')}
              </Button>
              <Button variant="outline" onClick={onToggle}>
                {org.enabled ? t('meraki.org.pause') : t('meraki.org.resume')}
              </Button>
              <Button variant="danger" onClick={onDelete}>
                {t('common:actions.delete')}
              </Button>
            </>
          )}
        </Inline>
      </Stack>
    </ItemRow>
  );
}

function ProviderPage({ provider }: { provider: CloudProvider }) {
  const { t } = useTranslation('system');
  const service = t(`cloud.provider.${provider}`);
  const canConfig = useCan('manage_config');
  const canCredentials = useCan('manage_credentials');
  const [adding, setAdding] = useState(false);
  const [timing, setTiming] = useState<CloudOrg | null>(null);
  const [deleting, setDeleting] = useState<CloudOrg | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const list = useLoad(
    () =>
      Promise.all([api.listCloudOrgs(), api.listCloudProviders()]).then(([orgs, providers]) => ({
        orgs: orgs.filter((o) => o.provider === provider),
        info: providers.find((p) => p.provider === provider) ?? null,
      })),
    [provider],
    { initial: { orgs: [] as CloudOrg[], info: null as CloudProviderInfo | null } },
  );
  const { data, loading, reload: load } = list;
  const { orgs, info } = data;
  useSyncWatch(orgs.some(cloudSyncPending), load, load);

  // Apart from the page's own load: a credentials read that failed only leaves the names out.
  const { data: creds, reload: loadCreds } = useLoad(() => api.listCredentials(), [], {
    initial: null as CredentialSummary[] | null,
    enabled: canCredentials,
  });
  const saved = useMemo(
    () => (creds && info ? savedTokens(creds, info.credential_kind) : []),
    [creds, info],
  );
  const reload = useCallback(() => {
    load();
    if (canCredentials) loadCreds();
  }, [load, loadCreds, canCredentials]);

  const toggle = (org: CloudOrg) => {
    setActionError(null);
    api
      .updateCloudOrg(org.id, { enabled: !org.enabled, interval_secs: org.interval_secs })
      .then(load)
      .catch((e: unknown) => setActionError(errMsg(e, t('cloud.err.update'))));
  };

  const addButton =
    canConfig && info ? (
      <Button type="button" variant="primary" onClick={() => setAdding(true)}>
        {t('meraki.orgs.add')}
      </Button>
    ) : undefined;

  return (
    <Page layout="sections">
      <PageHeader
        title={service}
        writePermission="manage_config"
        trail={[
          { label: t('nav:sections.settings') },
          { label: t('nav:settings.integrations'), to: '/settings/integrations' },
          { label: service },
        ]}
        note={t('cloud.note')}
      />
      <LoadGate load={list}>
        {actionError && <p className="form-error">{actionError}</p>}
        <Card title={t('meraki.orgs.title')} actions={addButton}>
          {orgs.length > 0 ? (
            <ItemList>
              {orgs.map((o) => (
                <OrgRow
                  key={o.id}
                  org={o}
                  creds={creds}
                  canConfig={canConfig}
                  onChanged={load}
                  onInterval={() => setTiming(o)}
                  onToggle={() => toggle(o)}
                  onDelete={() => setDeleting(o)}
                />
              ))}
            </ItemList>
          ) : loading ? (
            <p className="muted">{t('common:loading')}</p>
          ) : (
            <EmptyState text={t('cloud.orgs.empty', { service })} action={addButton} />
          )}
        </Card>
      </LoadGate>

      {adding && info && (
        <AddOrgModal
          provider={provider}
          info={info}
          saved={saved}
          onClose={() => setAdding(false)}
          onSaved={reload}
        />
      )}
      {timing && <IntervalModal org={timing} onClose={() => setTiming(null)} onSaved={load} />}
      {deleting && (
        <ConfirmDeleteModal
          title={t('meraki.delete.title')}
          onConfirm={() => api.deleteCloudOrg(deleting.id)}
          errorFallback={t('meraki.err.delete')}
          onClose={() => setDeleting(null)}
          onDone={() => {
            setDeleting(null);
            load();
          }}
        >
          <Trans
            t={t}
            i18nKey="cloud.delete.body"
            values={{ name: deleting.name }}
            components={{ b: <strong /> }}
          />
        </ConfirmDeleteModal>
      )}
    </Page>
  );
}

export function CloudIntegrationPage() {
  const provider = cloudProviderOf(useParams().provider);
  if (!provider) return <Navigate to="/settings/integrations" replace />;
  return <ProviderPage key={provider} provider={provider} />;
}
