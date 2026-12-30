// SPDX-License-Identifier: AGPL-3.0-only
// The first step of Settings ▸ Support: the questions that decide what is asked next, and the
// fields that follow from the answers (ADR-300 decision 19). A question appears once the one before
// it is answered.

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Stack } from '../components/ui/Page';
import { CheckField, FieldGroup } from '../components/ui/FormLayout';
import { Field, RequiredMark, Select, TextArea, TextInput } from '../components/ui/Field';
import { DateTimeInput } from '../components/ui/WallTimeInput';
import { Facts } from '../components/ui/Facts';
import { OpenOutsideIcon } from '../components/ui/icons';
import { NodePicker } from '../components/NodePicker/NodePicker';
import { AddNodeModal } from '../components/AddNodeModal/AddNodeModal';
import { useCan } from '../store';
import { api } from '../services/api';
import { formatScheduleTime } from '../lib/format';
import { DEVICE_CLASSES, type NodeGroup } from '../types/api';
import {
  asksWhere,
  DEVICE_VALUES,
  deviceErrors,
  GITHUB_FIELDS,
  githubList,
  isoOf,
  logsCapped,
  logsWantedFrom,
  NAME_MAX,
  nowS,
  OTHER_MAX,
  PROBLEM_AREAS,
  problemErrors,
  problemRouted,
  type DeviceDraft,
  type GithubDraft,
  type GithubTopic,
  type ProblemDraft,
} from './supportFile';

/** One of a few, with nothing chosen until the person chooses. */
export function Choice<V extends string>({
  label,
  value,
  options,
  onChange,
  error,
}: {
  label: string;
  value: V | '';
  options: readonly { value: V; label: string }[];
  onChange: (value: V | '') => void;
  error?: string | null;
}) {
  const { t } = useTranslation('system');
  return (
    <Field label={label} required error={error}>
      <Select
        value={value}
        onChange={(e) => onChange(options.find((o) => o.value === e.target.value)?.value ?? '')}
      >
        <option value="">{t('support.choose')}</option>
        {options.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </Select>
    </Field>
  );
}

export function ProblemForm({
  draft,
  tried,
  nodeLabel,
  onChange,
}: {
  draft: ProblemDraft;
  /** Errors are not shown on a form nobody has sent. */
  tried: boolean;
  nodeLabel: string | undefined;
  onChange: (patch: Partial<ProblemDraft>) => void;
}) {
  const { t } = useTranslation('system');
  const now = nowS();
  const errors = tried ? problemErrors(draft, now) : {};
  const from = logsWantedFrom(draft.since, now);
  return (
    <>
      <Choice
        label={t('support.problem.area')}
        value={draft.area}
        onChange={(area) => onChange({ area })}
        options={PROBLEM_AREAS.map((a) => ({ value: a, label: t(`support.problem.areas.${a}`) }))}
      />
      {asksWhere(draft.area) && (
        <Choice
          label={t('support.problem.where')}
          value={draft.where}
          onChange={(where) => onChange({ where })}
          options={[
            { value: 'node', label: t('support.problem.oneNode') },
            { value: 'all', label: t('support.problem.all') },
          ]}
        />
      )}
      {asksWhere(draft.area) && draft.where === 'node' && (
        <Field label={t('support.node')} required>
          <NodePicker
            value={draft.node?.id ?? null}
            valueLabel={nodeLabel}
            onChange={(node) => onChange({ node })}
            placeholder={t('support.nodePick')}
          />
        </Field>
      )}
      {problemRouted(draft) && (
        <>
          <Field
            label={t('support.problem.what')}
            required
            error={errors.what && t(`support.problem.error.${errors.what}`)}
          >
            <TextArea
              className="sup-what"
              rows={4}
              value={draft.what}
              onChange={(e) => onChange({ what: e.target.value })}
              placeholder={t('support.problem.whatExample')}
            />
          </Field>
          <FieldGroup
            label={
              <>
                {t('support.problem.since')}
                <RequiredMark />
              </>
            }
            error={errors.since && t(`support.problem.error.${errors.since}`)}
            status={
              <>
                {t(
                  from !== null && logsCapped(draft.since, now)
                    ? 'support.problem.logsWeek'
                    : 'support.problem.logsWhy',
                )}
                {from !== null && (
                  <>
                    <br />
                    {t('support.problem.logs', { from: formatScheduleTime(isoOf(from)) })}
                  </>
                )}
              </>
            }
          >
            <DateTimeInput
              value={draft.since}
              onChange={(since) => onChange({ since })}
              label={t('support.problem.since')}
              past
            />
          </FieldGroup>
        </>
      )}
    </>
  );
}

export function DeviceForm({
  draft,
  tried,
  nodeLabel,
  onChange,
  onNode,
  onAdded,
}: {
  draft: DeviceDraft;
  tried: boolean;
  nodeLabel: string | undefined;
  onChange: (patch: Partial<DeviceDraft>) => void;
  /** Another node, and so another device. */
  onNode: (node: DeviceDraft['node']) => void;
  onAdded: (id: string) => void;
}) {
  const { t } = useTranslation('system');
  const canAdd = useCan('manage_config');
  /** The folders for the add dialog; its being there is what opens the dialog. */
  const [adding, setAdding] = useState<NodeGroup[] | null>(null);
  const errors = tried ? deviceErrors(draft) : {};
  const openAdd = () => {
    api
      .listNodeGroups()
      .then(setAdding)
      // Without the folders the dialog files the node ungrouped, which it can always do.
      .catch(() => setAdding([]));
  };
  return (
    <>
      <Field label={t('support.node')} required>
        <NodePicker
          value={draft.node?.id ?? null}
          valueLabel={nodeLabel}
          onChange={onNode}
          placeholder={t('support.nodePick')}
          kind="device"
          action={canAdd ? { label: t('support.device.addNode'), onClick: openAdd } : undefined}
        />
      </Field>
      {draft.node &&
        (draft.known ? (
          <FieldGroup
            label={t('support.device.known')}
            action={
              <button type="button" className="sup-link" onClick={() => onChange({ known: false })}>
                {t('support.device.change')}
              </button>
            }
          >
            <Facts
              layout="inline"
              items={[
                {
                  label: t('nodes:field.deviceClass'),
                  value: t(`nodes:deviceClass.${draft.deviceClass}`),
                },
                { label: t('nodes:field.maker'), value: draft.vendor },
                ...(draft.model ? [{ label: t('nodes:field.model'), value: draft.model }] : []),
              ]}
            />
          </FieldGroup>
        ) : (
          <>
            <Choice
              label={t('nodes:field.deviceClass')}
              value={draft.deviceClass}
              onChange={(deviceClass) => onChange({ deviceClass })}
              options={DEVICE_CLASSES.map((c) => ({ value: c, label: t(`nodes:deviceClass.${c}`) }))}
              error={errors.class && t(`support.device.error.${errors.class}`)}
            />
            <Field
              label={t('nodes:field.maker')}
              required
              error={errors.vendor && t(`support.device.error.${errors.vendor}`)}
            >
              <TextInput
                value={draft.vendor}
                onChange={(e) => onChange({ vendor: e.target.value })}
                maxLength={NAME_MAX}
                placeholder={t('nodes:field.makerPlaceholder')}
              />
            </Field>
            <Field label={t('nodes:field.model')}>
              <TextInput
                value={draft.model}
                onChange={(e) => onChange({ model: e.target.value })}
                maxLength={NAME_MAX}
                placeholder={t('nodes:field.modelPlaceholder')}
              />
            </Field>
          </>
        ))}
      {draft.node && (
        <>
          <FieldGroup label={t('support.device.wanted')}>
            <Stack gap={4}>
              {DEVICE_VALUES.map((v) => (
                <CheckField
                  key={v}
                  checked={draft.wanted.includes(v)}
                  onChange={(on) =>
                    onChange({
                      wanted: on ? [...draft.wanted, v] : draft.wanted.filter((w) => w !== v),
                    })
                  }
                  label={t(`support.device.value.${v}`)}
                />
              ))}
            </Stack>
          </FieldGroup>
          <Field label={t('support.device.other')}>
            <TextArea
              className="sup-what"
              rows={3}
              value={draft.other}
              onChange={(e) => onChange({ other: e.target.value })}
              maxLength={OTHER_MAX}
              placeholder={t('support.device.otherExample')}
            />
          </Field>
        </>
      )}
      {adding && (
        <AddNodeModal
          groups={adding}
          groupId={null}
          onClose={() => setAdding(null)}
          onCreated={(id) => {
            setAdding(null);
            onAdded(id);
          }}
        />
      )}
    </>
  );
}

/** What is posted on GitHub by the person who asks: Yagra only opens GitHub's form, filled in. */
export function GithubForm({
  topic,
  draft,
  tried,
  onChange,
}: {
  topic: GithubTopic;
  draft: GithubDraft;
  tried: boolean;
  onChange: (patch: Partial<GithubDraft>) => void;
}) {
  const { t } = useTranslation('system');
  return (
    <>
      <div>
        <a
          className="btn btn-outline"
          href={githubList(topic)}
          target="_blank"
          rel="noopener noreferrer"
        >
          {t(topic === 'feature' ? 'support.github.seeFeature' : 'support.github.seeQuestion')}
          <OpenOutsideIcon />
        </a>
      </div>
      {GITHUB_FIELDS[topic].map((f) => (
        <Field
          key={f}
          label={t(`support.github.${f}`)}
          required
          error={tried && draft[f].trim() === '' ? t('support.enter') : null}
        >
          <TextArea
            className="sup-what"
            rows={4}
            value={draft[f]}
            onChange={(e) => onChange({ [f]: e.target.value })}
            placeholder={t(`support.github.${f}Example`)}
          />
        </Field>
      ))}
      <Facts
        items={[
          { label: t('support.github.where'), value: t('support.github.whereValue') },
          ...(topic === 'question' ? [{ label: 'Yagra', value: __APP_VERSION__ }] : []),
        ]}
      />
    </>
  );
}
