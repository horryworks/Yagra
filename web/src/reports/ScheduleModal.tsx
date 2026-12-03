// SPDX-License-Identifier: AGPL-3.0-only
// Schedule editor — create/edit a preset cadence for a report definition. The time is a wall time
// in the schedule's zone (ADR-221): the display zone for a new one, its own for an existing one.
// Daily adds a box per weekday, untick one to skip it; weekly picks its one day; monthly a
// day-of-month (ADR-279). An Admin also picks the channels a scheduled run is sent to and the
// language of the message.

import { useState } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { Modal } from '../components/ui/Modal';
import { Field, Select } from '../components/ui/Field';
import { CheckField, FieldGroup, FieldValue, Fields } from '../components/ui/FormLayout';
import { CheckList } from '../components/ui/CheckList';
import { ScreenLink } from '../components/ui/ScreenLink';
import { api } from '../services/api';
import { done } from '../lib/submitState';
import { useSubmit } from '../lib/useSubmit';
import { useLoad } from '../lib/useLoad';
import { FormError, FormFooter } from '../components/ui/FormFooter';
import { useCan } from '../store';
import {
  MESSAGE_LANGUAGES,
  type ReportDefinition,
  type Cadence,
  type MessageLanguage,
  type NotificationChannel,
  type ReportSchedule,
  type WebuiUrl,
} from '../types/api';
import { WEEKDAY_KEYS, WEEKDAY_ORDER } from '../lib/cadence';
import { SELECTABLE_CADENCES } from '../lib/cadence';
import {
  channelsToSave,
  dayFieldsToSave,
  defaultMessageLanguage,
  dialogStart,
  reportChannelOptions,
} from './scheduleDays';
import { timeValue } from '../lib/format';
import { scheduleZone, zoneAbbreviation } from '../lib/timeZone';
import { TimeOfDayInput } from '../components/ui/WallTimeInput';

interface Props {
  definitions: ReportDefinition[];
  /** The schedule to edit, or null to create a new one. */
  schedule: ReportSchedule | null;
  onClose: () => void;
  onSaved: () => void;
}

export function ScheduleModal({ definitions, schedule, onClose, onSaved }: Props) {
  const { t, i18n } = useTranslation('reports');
  // Where a run is sent leaves the deployment, so only ManageSystem chooses it (ADR-279 decision 9).
  const canSend = useCan('manage_system');
  const [definitionId, setDefinitionId] = useState(
    schedule?.definition_id ?? definitions[0]?.id ?? '',
  );
  // 🚨 A stored `unknown` cadence (written by a newer core) stays `unknown` until the operator
  // picks one. This used to open on `daily`, and Save then wrote daily — so opening a monthly
  // report's schedule on an older bundle and pressing Save turned it into a nightly one, with
  // nothing on screen saying the cadence had changed. `troubleshoot/scheduleForm.ts` refuses the
  // same case for the same reason; this is its twin catching up.
  const [start] = useState(() => dialogStart(schedule));
  const [frequency, setFrequency] = useState<Cadence>(start.frequency);
  const [days, setDays] = useState<Set<string>>(() => new Set(start.dailyDays.map(String)));
  const [dayOfWeek, setDayOfWeek] = useState<number>(start.weeklyDay);
  const [channels, setChannels] = useState<Set<string>>(() => new Set(schedule?.channel_ids ?? []));
  const [language, setLanguage] = useState<MessageLanguage>(
    schedule?.message_language ?? defaultMessageLanguage(i18n.language),
  );
  // The channel list is ManageSystem to read; an Operator is never asked for it.
  const channelList = useLoad(() => api.listNotificationChannels(), [], {
    initial: [] as NotificationChannel[],
    enabled: canSend,
  });
  const webui = useLoad(() => api.getWebuiUrl(), [], {
    initial: null as WebuiUrl | null,
    enabled: canSend,
  });
  const channelOptions = reportChannelOptions(channelList.data);
  const [dayOfMonth, setDayOfMonth] = useState<number>(schedule?.day_of_month ?? 1);
  const [time, setTime] = useState<string>(
    timeValue(schedule?.at_hour ?? 9, schedule?.at_minute ?? 0),
  );
  const [enabled, setEnabled] = useState(schedule?.enabled ?? true);
  const zone = scheduleZone(schedule?.time_zone, !schedule);
  const form = useSubmit({ errorFallback: t('schedule.err.saveFailed'), onDone: onSaved });

  function save() {
    if (!definitionId) {
      form.refuse(t('schedule.err.chooseReport'));
      return;
    }
    if (frequency === 'unknown') {
      form.refuse(t('schedule.err.chooseFrequency'));
      return;
    }
    // `''` is a box that cannot be read; `Number('')` is 0, which read it as midnight.
    const [h, m] = time.split(':');
    const at_hour = Number(h);
    const at_minute = Number(m);
    if (time === '' || !Number.isFinite(at_hour) || !Number.isFinite(at_minute)) {
      form.refuse(t('schedule.err.invalidTime'));
      return;
    }
    const dayFields = dayFieldsToSave(frequency, [...days].map(Number), dayOfWeek);
    if (!dayFields) {
      form.refuse(t('schedule.err.chooseDays'));
      return;
    }
    const body = {
      definition_id: definitionId,
      frequency,
      ...dayFields,
      message_language: language,
      // Only a caller who may change the channels sends them; the server keeps them otherwise.
      ...(canSend ? { channel_ids: channelsToSave(channels, channelOptions) } : {}),
      day_of_month: frequency === 'monthly' ? dayOfMonth : null,
      at_hour,
      at_minute,
      time_zone: zone,
      enabled,
    };
    form.submit(async () => {
      if (schedule) await api.updateReportSchedule(schedule.id, body);
      else await api.createReportSchedule(body);
      return done();
    });
  }

  return (
    <Modal
      title={schedule ? t('schedule.editTitle') : t('schedule.newTitle')}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={save}
          submitLabel={t('schedule.save')}
          busyLabel={t('schedule.saving')}
        />
      }
    >
      <Fields>
        <Field label={t('schedule.report')} required>
          <Select value={definitionId} onChange={(e) => setDefinitionId(e.target.value)}>
            {definitions.map((d) => (
              <option key={d.id} value={d.id}>
                {d.name}
              </option>
            ))}
          </Select>
        </Field>

        <Field label={t('schedule.frequency')}>
          <Select
            value={frequency}
            onChange={(e) => setFrequency(e.target.value as Cadence)}
          >
            {/* Iterated from the deliberate subset, so a cadence added to the backend either
                appears here or is consciously excluded — never silently missing. */}
            {frequency === 'unknown' && (
              <option value="unknown" disabled>
                {t('schedule.freqChoose')}
              </option>
            )}
            {SELECTABLE_CADENCES.map((f) => (
              <option key={f} value={f}>
                {t(`schedule.freq.${f}`)}
              </option>
            ))}
          </Select>
        </Field>

        {frequency === 'daily' && (
          <FieldGroup label={t('schedule.days')}>
            <CheckList
              items={WEEKDAY_ORDER.map((d) => ({
                key: String(d),
                label: t(`weekday.${WEEKDAY_KEYS[d]}`),
              }))}
              selected={days}
              onChange={setDays}
            />
          </FieldGroup>
        )}

        {frequency === 'weekly' && (
          <Field label={t('schedule.dayOfWeek')}>
            <Select value={String(dayOfWeek)} onChange={(e) => setDayOfWeek(Number(e.target.value))}>
              {WEEKDAY_ORDER.map((d) => (
                <option key={d} value={d}>
                  {t(`weekday.${WEEKDAY_KEYS[d]}`)}
                </option>
              ))}
            </Select>
          </Field>
        )}

        {frequency === 'monthly' && (
          <Field label={t('schedule.dayOfMonth')}>
            <Select
              value={String(dayOfMonth)}
              onChange={(e) => setDayOfMonth(Number(e.target.value))}
            >
              {Array.from({ length: 28 }, (_, i) => i + 1).map((d) => (
                <option key={d} value={d}>
                  {d}
                </option>
              ))}
            </Select>
          </Field>
        )}

        <Field label={t('schedule.time', { zone: zoneAbbreviation(zone) })}>
          <TimeOfDayInput value={time} onChange={setTime} />
        </Field>

        <CheckField checked={enabled} onChange={setEnabled} label={t('schedule.enabled')} />

        {canSend ? (
          <FieldGroup
            label={t('schedule.sendTo')}
            status={
              channels.size > 0 && webui.data && !webui.data.url ? (
                <Trans
                  t={t}
                  i18nKey="schedule.noWebui"
                  components={{ lnk: <ScreenLink to="/settings/system" /> }}
                />
              ) : null
            }
          >
            {channelOptions.length > 0 ? (
              <CheckList
                items={channelOptions}
                selected={channels}
                onChange={setChannels}
              />
            ) : (
              <FieldValue>{t('schedule.noChannels')}</FieldValue>
            )}
          </FieldGroup>
        ) : (
          (schedule?.channel_ids.length ?? 0) > 0 && (
            <Field label={t('schedule.sendTo')}>
              <FieldValue>
                {t('schedule.channelCount', { count: schedule?.channel_ids.length ?? 0 })}
              </FieldValue>
            </Field>
          )
        )}

        <Field label={t('schedule.language')}>
          <Select value={language} onChange={(e) => setLanguage(e.target.value as MessageLanguage)}>
            {MESSAGE_LANGUAGES.map((l) => (
              <option key={l} value={l}>
                {t(`schedule.lang.${l}`)}
              </option>
            ))}
          </Select>
        </Field>

        <FormError form={form} />
      </Fields>
    </Modal>
  );
}
