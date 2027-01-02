// SPDX-License-Identifier: AGPL-3.0-only
// Add or edit a config rule (ADR-301 stage 2). While it is filled in, the dialog says how the fleet
// stands under it, and how many alerts saving it opens.

import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api, ApiError } from '../services/api';
import type { ConfigBackupRow, ConfigRuleCounts, ConfigRuleInput, ConfigRuleView } from '../types/api';
import { Field, TextInput } from '../components/ui/Field';
import { FieldGroup, Fields } from '../components/ui/FormLayout';
import { FormFooter } from '../components/ui/FormFooter';
import { GroupPicker } from '../components/ui/GroupPicker';
import { Modal } from '../components/ui/Modal';
import { MultiSelectList } from '../components/ui/MultiSelectList';
import { Segmented } from '../components/ui/Segmented';
import { useEntityNames } from '../components/ui/entityNames';
import { severityLabel } from '../lib/format';
import { groupOptions } from '../lib/nodeTree';
import { done } from '../lib/submitState';
import { useDebouncedValue } from '../lib/useDebouncedValue';
import { useLoad } from '../lib/useLoad';
import { useSubmit } from '../lib/useSubmit';
import { modelsIn } from './configBackupFilters';
import {
  canSave,
  CONFIG_RULE_SEVERITIES,
  modelChoices,
  NEW_RULE,
  newAlerts,
  ruleInput,
  trialOf,
  type ConfigRuleSeverity,
} from './configRules';
import { MAX_CHARS } from './configSearch';

/** A scan of every stored configuration is heavier than a name search, so it waits longer. */
const TRY_AFTER_MS = 600;

export function ConfigRuleModal({
  rule,
  onClose,
  onDone,
}: {
  /** The rule to edit, or nothing for a new one. */
  rule?: ConfigRuleView;
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('nodes');
  const { groups } = useEntityNames();
  const folders = useMemo(() => groupOptions(groups), [groups]);
  const was = useMemo(() => (rule ? ruleInput(rule) : null), [rule]);
  const [form, setForm] = useState<ConfigRuleInput>(was ?? NEW_RULE);
  const set = (change: Partial<ConfigRuleInput>) => setForm((f) => ({ ...f, ...change }));
  const backups = useLoad(() => api.listConfigBackups(), [], { initial: [] as ConfigBackupRow[] });
  const models = useMemo(
    () => modelChoices(modelsIn(backups.data), form.models).map((m) => ({ value: m, label: m })),
    [backups.data, form.models],
  );
  const save = useSubmit({ errorFallback: t('configRules.err.save'), onDone });

  const submit = () => {
    if (!canSave(form)) return;
    const body = { ...form, name: form.name.trim(), line: form.line.trim() };
    save.submit(() =>
      (rule ? api.updateConfigRule(rule.id, body) : api.createConfigRule(body)).then(() => done()),
    );
  };

  return (
    <Modal
      title={rule ? t('configRules.edit') : t('configRules.add')}
      onClose={onClose}
      footer={
        <FormFooter
          form={save}
          onClose={onClose}
          onSubmit={submit}
          submitLabel={rule ? t('common:actions.save') : t('common:actions.add')}
          canSubmit={canSave(form)}
        />
      }
    >
      <Fields>
        <Field label={t('configRules.cols.name')} required>
          <TextInput
            value={form.name}
            maxLength={120}
            onChange={(e) => set({ name: e.target.value })}
            autoFocus
          />
        </Field>
        <FieldGroup label={t('configRules.cols.line')}>
          <Segmented
            ariaLabel={t('configRules.cols.line')}
            options={[
              { value: 'absent', label: t('configRules.absent') },
              { value: 'present', label: t('configRules.present') },
            ]}
            value={form.must_exist ? 'present' : 'absent'}
            onChange={(v) => set({ must_exist: v === 'present' })}
          />
          <TextInput
            className="mono"
            aria-label={t('configRules.cols.line')}
            value={form.line}
            maxLength={MAX_CHARS}
            placeholder="transport input telnet"
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => set({ line: e.target.value })}
          />
        </FieldGroup>
        <FieldGroup label={t('configRules.compare')}>
          <Segmented
            ariaLabel={t('configRules.compare')}
            options={[
              { value: 'start', label: t('configRules.fromStart') },
              { value: 'anywhere', label: t('configRules.anywhere') },
            ]}
            value={form.from_line_start ? 'start' : 'anywhere'}
            onChange={(v) => set({ from_line_start: v === 'start' })}
          />
        </FieldGroup>
        {models.length > 0 && (
          <FieldGroup
            label={form.models.length === 0 ? t('configRules.modelsAll') : t('configRules.models')}
          >
            <MultiSelectList
              label={t('configRules.models')}
              options={models}
              selected={form.models}
              onToggle={(m) =>
                set({
                  models: form.models.includes(m)
                    ? form.models.filter((x) => x !== m)
                    : [...form.models, m],
                })
              }
              onClear={() => set({ models: [] })}
            />
          </FieldGroup>
        )}
        <Field label={t('configRules.folder')}>
          <GroupPicker
            options={folders}
            value={form.group_id ?? ''}
            emptyOption={t('configRules.allFolders')}
            onChange={(id) => set({ group_id: id || null })}
          />
        </Field>
        <FieldGroup label={t('configRules.cols.notify')}>
          <Segmented
            ariaLabel={t('configRules.cols.notify')}
            options={[
              { value: '', label: t('configRules.notify.list') },
              ...CONFIG_RULE_SEVERITIES.map((s) => ({ value: s, label: severityLabel(s) })),
            ]}
            value={form.severity ?? ''}
            onChange={(v) => set({ severity: v === '' ? null : (v as ConfigRuleSeverity) })}
          />
        </FieldGroup>
        <Trial was={was} form={form} />
      </Fields>
    </Modal>
  );
}

/** How the fleet stands under the rule as it is being typed. */
function Trial({ was, form }: { was: ConfigRuleInput | null; form: ConfigRuleInput }) {
  const { t } = useTranslation('nodes');
  // Compared as text: the form is a new object on every keystroke, a name's included.
  const asked = JSON.stringify(trialOf(form));
  const settled = useDebouncedValue(asked, TRY_AFTER_MS);
  const [refused, setRefused] = useState(false);
  const trial = useLoad(
    async () => {
      const body = JSON.parse(settled) as ReturnType<typeof trialOf>;
      setRefused(false);
      if (!body) return null;
      try {
        return await api.tryConfigRule(body);
      } catch (e) {
        if (!(e instanceof ApiError && e.code === 'config_rule_names_secret')) throw e;
        setRefused(true);
        return null;
      }
    },
    [settled],
    { initial: null as ConfigRuleCounts | null, errorFallback: t('configRules.err.try') },
  );
  if (asked === 'null') return null;
  if (asked !== settled || trial.loading) {
    return (
      <p className="form-status" role="status">
        {t('configRules.trying')}
      </p>
    );
  }
  if (refused || trial.error) {
    return (
      <p className="form-error" role="alert">
        {refused ? t('configRules.err.secret') : trial.error}
      </p>
    );
  }
  if (!trial.data) return null;
  const opens = newAlerts(was, form, trial.data);
  return (
    <div role="status">
      <p className="form-status">
        {t('configRules.trial', {
          violations: trial.data.violations,
          passed: trial.data.passed,
          undecided: trial.data.undecided,
          notChecked: trial.data.not_checked,
        })}
      </p>
      {opens > 0 && (
        <p className="form-status">
          <strong>{t('configRules.opens', { count: opens })}</strong>
        </p>
      )}
    </div>
  );
}
