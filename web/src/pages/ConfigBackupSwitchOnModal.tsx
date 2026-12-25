// SPDX-License-Identifier: AGPL-3.0-only
// Switching config backup on for many nodes at once (ADR-224 decisions 6 and 10-12), from the
// inventory tree and from Nodes ▸ Config backups. The server says where each node stands; the dialog
// asks for what is missing: a model for the nodes none is known for, and for those never set up,
// whether they stay off telnet - otherwise Yagra tries SSH and moves to telnet when SSH does not
// connect (ADR-242) - and which CLI logins they try, in order (ADR-240 Inc.2 decision 12). Nothing
// is ticked at first, so starting tries only the logins a person picked. Nodes with settings keep
// their own. What is sent is `configBackupPlan.ts`.

import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Modal } from '../components/ui/Modal';
import { FormError, FormFooter } from '../components/ui/FormFooter';
import { CheckField, FieldGroup, Fields } from '../components/ui/FormLayout';
import { Select } from '../components/ui/Field';
import { CredentialPicker } from '../components/ui/CredentialPicker';
import { Callout } from '../components/ui/Section';
import { api } from '../services/api';
import { useCan, useScope } from '../store';
import { done } from '../lib/submitState';
import { useSubmit } from '../lib/useSubmit';
import { useLoad } from '../lib/useLoad';
import { isCliCredentialKind } from '../lib/credentialKinds';
import type { ConfigBackupPlan } from '../types/api';
import { loginsEmptyText, orderToSend } from '../components/NodeDetail/configBackupForm';
import {
  autoSaveOwed,
  MODEL_ROWS_MAX,
  sharedPick,
  switchOnOf,
  type ModelPicks,
  type SwitchOnTarget,
} from './configBackupPlan';
import '../components/ui/CheckList.css';

interface Props {
  target: SwitchOnTarget;
  onClose: () => void;
  onSaved: () => void;
}

const NOTHING: ConfigBackupPlan = { nodes: [], not_devices: 0, models: [], save_models: [] };

export function ConfigBackupSwitchOnModal({ target, onClose, onSaved }: Props) {
  const { t } = useTranslation('nodes');
  const [sshOnly, setSshOnly] = useState(false);
  const [picks, setPicks] = useState<ModelPicks>({});
  // The logins picked, in order. Every login at once is the picker's "select all" row (ADR-256
  // decision 9); ticked in the try order it is sent as the API's `null`, so the nodes follow
  // Credentials & secrets (ADR-240 decision 15).
  const [order, setOrder] = useState<string[]>([]);
  // Off every time: it sends the save command to devices (ADR-222 Inc.13).
  const fleetWide = useScope() === 'All';
  const canSave = useCan('save_device_config') && fleetWide;
  const [autoSave, setAutoSave] = useState(false);
  // The backups are on and only automatic save failed: the nodes it is still to be switched on
  // for. From then on the dialog asks for that alone.
  const [owed, setOwed] = useState<string[]>([]);
  const form = useSubmit({ errorFallback: t('config.err.save'), onDone: onSaved });
  // Read once, when the dialog opens: the target does not change while it is up.
  const plan = useLoad(
    () => api.planConfigBackups(target.kind === 'group' ? { group_id: target.id } : { node_ids: target.ids }),
    [],
    { initial: null as ConfigBackupPlan | null, errorFallback: t('config.err.list') },
  );
  const creds = useLoad(() => api.listCredentials(), [], {
    initial: [],
    errorFallback: t('config.err.logins'),
  });
  const logins = useMemo(() => creds.data.filter((c) => isCliCredentialKind(c.kind)), [creds.data]);
  const known = plan.data ?? NOTHING;
  const on = useMemo(() => switchOnOf(known, picks), [known, picks]);
  const all = sharedPick(on.unmodelled, picks);
  const saving = canSave && autoSave && on.saveable > 0;
  const more = on.unmodelled.length - MODEL_ROWS_MAX;

  function save() {
    form.submit(async () => {
      const res = await api.switchConfigBackups({
        node_ids: on.ids,
        enabled: true,
        ...(on.fresh > 0 && {
          input: sshOnly ? 'ssh' : 'ssh_then_telnet',
          login_order: orderToSend(order, logins.map((c) => c.id)),
        }),
        ...(Object.keys(on.models).length > 0 && { models: on.models }),
        ...(saving && { auto_save: true }),
      });
      const left = res.auto_save_failed ? autoSaveOwed(known, picks, res.switched) : [];
      if (left.length === 0) return done();
      setOwed(left);
      return { kind: 'keepOpen', message: t('config.autoSave.err'), refresh: false };
    });
  }

  function saveOwed() {
    form.submit(async () => {
      const res = await api.switchConfigAutoSave({ node_ids: owed, enabled: true });
      // Declined by core (a backup or a model changed since the first try): not a success.
      if (res.unsupported.length > 0) throw new Error('not switched');
      return done();
    }, t('config.autoSave.err'));
  }

  const modelOptions = (
    <>
      <option value="">{t('config.list.switchOn.leaveOff')}</option>
      {known.models.map((m) => (
        <option key={m} value={m}>
          {m}
        </option>
      ))}
    </>
  );

  if (owed.length > 0) {
    // Closing is `onSaved`: the backups did change, so the list behind is read again either way.
    return (
      <Modal
        title={t('config.autoSave.confirmTitle', {
          what: t('config.autoSave.devices', { count: owed.length }),
        })}
        onClose={onSaved}
        footer={
          <FormFooter
            form={form}
            onClose={onSaved}
            onSubmit={saveOwed}
            submitLabel={t('config.autoSave.confirmLabel')}
          />
        }
      >
        <Fields>
          <Callout tone="warning">{t('config.autoSave.confirm', { count: owed.length })}</Callout>
          <FormError form={form} />
        </Fields>
      </Modal>
    );
  }

  return (
    <Modal
      title={
        plan.data ? t('config.list.switchOn.title', { count: on.ids.length }) : t('config.list.switchOn.titleAny')
      }
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={save}
          canSubmit={on.ids.length > 0 && (on.fresh === 0 || order.length > 0)}
          submitLabel={t('config.list.switchOn.submit', { count: on.ids.length })}
        />
      }
    >
      <Fields>
        {plan.error && (
          <p className="form-error" role="alert">
            {plan.error}
          </p>
        )}
        {plan.data && known.nodes.length === 0 && <p className="form-status">{t('config.list.emptyOf.all')}</p>}
        {on.unmodelled.length > 0 && (
          <FieldGroup label={t('config.list.switchOn.unmodelled')}>
            <div className="checklist">
              <label className="checklist-row checklist-head">
                <span className="checklist-label">
                  {t('config.list.switchOn.allUnmodelled', { count: on.unmodelled.length })}
                </span>
                <Select
                  value={all ?? 'mixed'}
                  disabled={form.busy}
                  onChange={(e) => {
                    const model = e.target.value;
                    setPicks(Object.fromEntries(on.unmodelled.map((n) => [n.node_id, model])));
                  }}
                >
                  {all === null && (
                    <option value="mixed" disabled>
                      —
                    </option>
                  )}
                  {modelOptions}
                </Select>
              </label>
              <ul className="checklist-rows">
                {on.unmodelled.slice(0, MODEL_ROWS_MAX).map((n) => (
                  <li key={n.node_id}>
                    <label className="checklist-row">
                      <span className="checklist-label">{n.name}</span>
                      <Select
                        value={picks[n.node_id] ?? ''}
                        disabled={form.busy}
                        onChange={(e) => setPicks({ ...picks, [n.node_id]: e.target.value })}
                      >
                        {modelOptions}
                      </Select>
                    </label>
                  </li>
                ))}
                {more > 0 && (
                  <li className="checklist-row">{t('config.list.switchOn.more', { count: more })}</li>
                )}
              </ul>
            </div>
          </FieldGroup>
        )}
        {on.fresh > 0 && (
          <>
            <CheckField checked={sshOnly} onChange={setSshOnly} label={t('config.input.ssh')} />
            <FieldGroup label={t('config.logins')}>
              <CredentialPicker
                options={logins}
                selected={order}
                onChange={setOrder}
                disabled={form.busy}
                emptyText={loginsEmptyText(creds, t)}
              />
            </FieldGroup>
          </>
        )}
        {canSave && on.saveable > 0 && (
          <CheckField
            checked={autoSave}
            disabled={form.busy}
            onChange={setAutoSave}
            label={t('config.autoSave.too', { on: on.saveable, total: on.ids.length })}
          />
        )}
        {saving && (
          <Callout tone="warning">{t('config.autoSave.confirm', { count: on.saveable })}</Callout>
        )}
        {on.keeping > 0 && (
          <p className="form-status">{t('config.list.switchOn.keeping', { count: on.keeping })}</p>
        )}
        {on.already > 0 && (
          <p className="form-status">{t('config.list.switchOn.already', { count: on.already })}</p>
        )}
        {known.not_devices > 0 && (
          <p className="form-status">{t('config.list.switchOn.notDevices', { count: known.not_devices })}</p>
        )}
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}
