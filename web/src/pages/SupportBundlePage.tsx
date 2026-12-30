// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Support (ADR-297; the support bundle's screen before it). Makes one file to send to
// the developers, shows what is in it, and only then sends or downloads it (ADR-300).
//
// Core makes the file and holds it for thirty minutes; this screen starts it, asks how far it is
// once a second, and can stop it. The form stays filled in behind the result, so going back is not
// starting over.
//
// Shown only to a caller core will accept: the endpoints demand three permissions, and the screen
// asks for each so that it can name the one that is missing.

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router-dom';
import { PageHeader } from '../components/ui/PageHeader';
import { Page, Stack } from '../components/ui/Page';
import { Card } from '../components/ui/Card';
import { CheckField, Fields, FieldGroup, SaveNote } from '../components/ui/FormLayout';
import { Field, RequiredMark, Select, TextArea, TextInput } from '../components/ui/Field';
import { DateTimeInput } from '../components/ui/WallTimeInput';
import { Segmented } from '../components/ui/Segmented';
import { Button } from '../components/ui/Button';
import { Badge } from '../components/ui/Badge';
import { Callout } from '../components/ui/Section';
import { Facts } from '../components/ui/Facts';
import { ProgressBar } from '../components/ui/ProgressBar';
import { PermissionHint } from '../components/ui/PermissionHint';
import { useEntityNames } from '../components/ui/entityNames';
import { ChevronDownIcon } from '../components/ui/icons';
import { NodePicker } from '../components/NodePicker/NodePicker';
import { AddNodeModal } from '../components/AddNodeModal/AddNodeModal';
import { useCan } from '../store';
import { api, ApiError, errMsg } from '../services/api';
import { pollWhileVisible } from '../lib/sharedPoll';
import { saveBlob } from '../lib/download';
import { SupportRequestList } from './SupportRequestList';
import { displayTimeZone } from '../lib/timeZone';
import { formatBytes, formatCount, formatScheduleTime, unixToLocalInput } from '../lib/format';
import {
  DEVICE_CLASSES,
  type NodeGroup,
  type SupportFile,
  type SupportFileRequest,
  type SupportRequests,
  type SupportText,
} from '../types/api';
import {
  addressOk,
  DEVICE_VALUES,
  deviceErrors,
  deviceRequest,
  EMPTY_DEVICE,
  FILE_KEYS,
  isoOf,
  logsStartLate,
  logsWantedFrom,
  NAME_MAX,
  nowS,
  OTHER_MAX,
  problemErrors,
  problemRequest,
  PROGRESS_POLL_MS,
  SECTION_HOLDS,
  sectionRows,
  SUPPORT_KINDS,
  withKnown,
  withNode,
  type DeviceDraft,
  type DeviceField,
  type ProblemDraft,
  type ProblemField,
  type SupportKind,
} from './supportFile';
import './SupportBundlePage.css';

export function SupportBundlePage() {
  const { t } = useTranslation('nav');
  const canSystem = useCan('manage_system');
  const canCredentials = useCan('manage_credentials');
  const canAudit = useCan('view_audit');
  const missing = !canSystem
    ? 'manage_system'
    : !canCredentials
      ? 'manage_credentials'
      : !canAudit
        ? 'view_audit'
        : null;

  return (
    <Page layout="sections">
      <PageHeader
        title={t('settings.supportBundle')}
        trail={[{ label: t('sections.settings') }, { label: t('settings.supportBundle') }]}
      />
      {missing === null ? (
        <SupportFileMaker />
      ) : (
        <Card>
          <PermissionHint permission={missing} />
        </Card>
      )}
    </Page>
  );
}

function SupportFileMaker() {
  const { t, i18n } = useTranslation('system');
  const [params] = useSearchParams();
  const { nodeName } = useEntityNames();
  const [kind, setKind] = useState<SupportKind>('problem');
  const [device, setDevice] = useState<DeviceDraft>(EMPTY_DEVICE);
  const [draft, setDraft] = useState<ProblemDraft>(() => {
    const id = params.get('node');
    return {
      what: '',
      since: unixToLocalInput(nowS()),
      where: id ? 'node' : null,
      node: id ? { id, name: '' } : null,
    };
  });
  /** Set by the first press of the button: errors are not shown on a form nobody has sent. */
  const [tried, setTried] = useState(false);
  const [file, setFile] = useState<SupportFile | null>(null);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The moment the logs of the file being made were asked from. */
  const wanted = useRef<number | null>(null);

  /** Choose a node nobody picked from the list, if it is a device: only those can be read. What
   *  Yagra knows it to be is filled in, unless something was typed meanwhile. */
  const chooseDevice = useCallback((id: string) => {
    api
      .getNode(id)
      .then((n) => {
        if (n.kind !== 'device') return;
        setDevice((d) => withKnown(d, n));
      })
      // Left empty: the form asks for what is missing.
      .catch(() => undefined);
  }, []);
  const opened = params.get('node');
  useEffect(() => {
    if (opened) chooseDevice(opened);
  }, [opened, chooseDevice]);

  /** Only a deployment that says so may not send; one that has not answered refuses the request
   *  itself. */
  const [requests, setRequests] = useState<SupportRequests | null>(null);
  const canSend = requests?.can_send ?? true;
  const arrived = file?.send?.state === 'sent';
  useEffect(() => {
    api
      .listSupportRequests()
      .then(setRequests)
      .catch(() => undefined);
  }, [arrived]);
  const sentBefore = canSend && !!requests && requests.items.length > 0 && (
    <SupportRequestList items={requests.items} />
  );

  const making = file?.state === 'making' ? file.id : null;
  /** The file whose state changes without this screen: being made, or on its way. */
  const moving = file?.send?.state === 'sending' ? file.id : making;
  useEffect(() => {
    if (moving === null) return undefined;
    let gone = false;
    const ask = () => {
      api
        .getSupportFile(moving)
        .then((next) => {
          if (gone) return;
          if (next.state === 'failed') {
            setFile(null);
            setError(t(`support.failure.${next.failure ?? 'internal'}`));
          } else {
            setFile(next);
          }
        })
        .catch((e: unknown) => {
          // Anything but "core no longer has it" is asked again: a core that is restarting or a
          // network that dropped one request has not lost the file yet.
          if (gone || !(e instanceof ApiError) || e.status !== 404) return;
          setFile(null);
          setError(t('support.failure.gone'));
        });
    };
    const stop = pollWhileVisible(ask, PROGRESS_POLL_MS);
    return () => {
      gone = true;
      stop();
    };
  }, [moving, t]);

  const client = () => ({
    userAgent: navigator.userAgent,
    language: i18n.language,
    version: __APP_VERSION__,
    timeZone: displayTimeZone(),
  });

  const make = () => {
    setTried(true);
    if (kind === 'device') {
      if (Object.keys(deviceErrors(device)).length > 0) return;
      send(deviceRequest(device, false, client()));
      return;
    }
    const now = nowS();
    if (Object.keys(problemErrors(draft, now)).length > 0) return;
    wanted.current = logsWantedFrom(draft.since, now);
    send(problemRequest(draft, client()));
  };

  const send = (body: SupportFileRequest | null) => {
    if (!body) return;
    setError(null);
    setFile(null);
    setStarting(true);
    api
      .startSupportFile(body)
      .then(setFile)
      .catch((e: unknown) => setError(errMsg(e, t('support.failure.internal'))))
      .finally(() => setStarting(false));
  };

  /** Back to the form: core stops making the file, or drops the one it holds. */
  const discard = () => {
    if (!file) return;
    setFile(null);
    // Nothing to tell: it is gone either way, by this request or by its thirty minutes.
    api.discardSupportFile(file.id).catch(() => undefined);
  };

  if (file?.state === 'ready') {
    return (
      <>
        <Result
          file={file}
          canSend={canSend}
          onSent={setFile}
          wantedFrom={file.kind === 'problem' ? wanted.current : null}
          onBack={discard}
          onWider={() => send(deviceRequest(device, true, client()))}
        />
        {sentBefore}
      </>
    );
  }
  const busy = starting || making !== null;
  const labelOf = (node: { id: string; name: string } | null) =>
    node ? node.name || nodeName(node.id) : undefined;
  return (
    <>
      <Card
        footer={
          busy ? (
            <>
              <div className="sup-busy" role="status">
                <span>
                  {t(`support.step.${file?.step ?? 'collecting'}`)}
                  {!!file?.rows_read && ` ${t('support.device.rows', { n: formatCount(file.rows_read) })}`}
                </span>
                <ProgressBar value={null} label={t('support.making')} />
              </div>
              <Button variant="outline" onClick={discard} disabled={!file}>
                {t('support.stop')}
              </Button>
            </>
          ) : (
            <>
              {error && <SaveNote tone="error">{error}</SaveNote>}
              <Button variant="primary" onClick={make}>
                {t('support.make')}
              </Button>
            </>
          )
        }
      >
        <fieldset className="sup-set" disabled={busy}>
          <Stack gap={16}>
            <Segmented
              ariaLabel={t('support.kind.label')}
              value={kind}
              onChange={(v) => {
                setKind(v === 'device' ? 'device' : 'problem');
                setTried(false);
                setError(null);
              }}
              options={SUPPORT_KINDS.map((k) => ({ value: k, label: t(`support.kind.${k}`) }))}
            />
            {kind === 'problem' ? (
              <ProblemForm
                draft={draft}
                errors={tried ? problemErrors(draft, nowS()) : {}}
                nodeLabel={labelOf(draft.node)}
                onChange={(patch) => setDraft((d) => ({ ...d, ...patch }))}
              />
            ) : (
              <DeviceForm
                draft={device}
                errors={tried ? deviceErrors(device) : {}}
                nodeLabel={labelOf(device.node)}
                onChange={(patch) => setDevice((d) => ({ ...d, ...patch }))}
                onNode={(node) => {
                  setDevice((d) => withNode(d, node));
                  if (node) chooseDevice(node.id);
                }}
                onAdded={(id) => {
                  setDevice((d) => withNode(d, null));
                  chooseDevice(id);
                }}
              />
            )}
          </Stack>
        </fieldset>
      </Card>
      {sentBefore}
    </>
  );
}

function ProblemForm({
  draft,
  errors,
  nodeLabel,
  onChange,
}: {
  draft: ProblemDraft;
  errors: Partial<Record<ProblemField, string>>;
  nodeLabel: string | undefined;
  onChange: (patch: Partial<ProblemDraft>) => void;
}) {
  const { t } = useTranslation('system');
  const said = (f: ProblemField) => errors[f] && t(`support.problem.error.${errors[f]}`);
  const from = logsWantedFrom(draft.since, nowS());
  return (
    <Fields className="sup-fields">
      <Field label={t('support.problem.what')} required error={said('what')}>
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
        error={said('since')}
        status={
          from !== null &&
          t('support.problem.logs', { from: formatScheduleTime(isoOf(from)) })
        }
      >
        <DateTimeInput
          value={draft.since}
          onChange={(since) => onChange({ since })}
          label={t('support.problem.since')}
        />
      </FieldGroup>
      <FieldGroup
        label={
          <>
            {t('support.problem.where')}
            <RequiredMark />
          </>
        }
        error={said('where')}
      >
        <Segmented
          ariaLabel={t('support.problem.where')}
          value={draft.where ?? ''}
          onChange={(v) => onChange({ where: v === 'node' ? 'node' : 'all' })}
          options={[
            { value: 'node', label: t('support.problem.oneNode') },
            { value: 'all', label: t('support.problem.all') },
          ]}
        />
      </FieldGroup>
      {draft.where === 'node' && (
        <Field label={t('support.node')} required error={said('node')}>
          <NodePicker
            value={draft.node?.id ?? null}
            valueLabel={nodeLabel}
            onChange={(node) => onChange({ node })}
            placeholder={t('support.nodePick')}
          />
        </Field>
      )}
    </Fields>
  );
}

function DeviceForm({
  draft,
  errors,
  nodeLabel,
  onChange,
  onNode,
  onAdded,
}: {
  draft: DeviceDraft;
  errors: ReturnType<typeof deviceErrors>;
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
  const said = (f: DeviceField) => errors[f] && t(`support.device.error.${errors[f]}`);
  const openAdd = () => {
    api
      .listNodeGroups()
      .then(setAdding)
      // Without the folders the dialog files the node ungrouped, which it can always do.
      .catch(() => setAdding([]));
  };
  return (
    <Fields className="sup-fields">
      <Field label={t('support.node')} required error={said('node')}>
        <NodePicker
          value={draft.node?.id ?? null}
          valueLabel={nodeLabel}
          onChange={onNode}
          placeholder={t('support.nodePick')}
          kind="device"
          action={canAdd ? { label: t('support.device.addNode'), onClick: openAdd } : undefined}
        />
      </Field>
      <Field label={t('nodes:field.deviceClass')} required error={said('class')}>
        <Select
          value={draft.deviceClass}
          onChange={(e) => {
            const picked = DEVICE_CLASSES.find((c) => c === e.target.value);
            onChange({ deviceClass: picked ?? '' });
          }}
        >
          <option value="">{t('support.device.classPick')}</option>
          {DEVICE_CLASSES.map((c) => (
            <option key={c} value={c}>
              {t(`nodes:deviceClass.${c}`)}
            </option>
          ))}
        </Select>
      </Field>
      <Field label={t('nodes:field.maker')} required error={said('vendor')}>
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
    </Fields>
  );
}

/** Exactly what is published of a request its sender makes public. */
function Published({ text }: { text: SupportText }) {
  const { t } = useTranslation('system');
  return (
    <FieldGroup label={t('support.send.published')}>
      <div className="sup-published">
        <strong>{text.title}</strong>
        {text.body !== '' && text.body !== text.title && <p>{text.body}</p>}
        <Facts items={text.facts.map((f) => ({ label: f.name, value: f.value }))} />
      </div>
    </FieldGroup>
  );
}

function Result({
  file,
  canSend,
  onSent,
  wantedFrom,
  onBack,
  onWider,
}: {
  file: SupportFile;
  canSend: boolean;
  /** The file as core has it once sending has started. */
  onSent: (file: SupportFile) => void;
  wantedFrom: number | null;
  onBack: () => void;
  /** Read the device again, over a wider range. */
  onWider: () => void;
}) {
  const { t } = useTranslation('system');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [isPublic, setPublic] = useState(false);
  const [contact, setContact] = useState('');
  /** Set by pressing Send with an address that is not one. */
  const [checked, setChecked] = useState(false);
  const send = file.send;

  const fileLabel = (path: string) => {
    const key = FILE_KEYS[path];
    return key ? t(`support.file.${key}`) : path.replace(/^logs\/(remote\/)?/, '');
  };
  const said = file.notices.map((n) =>
    t(`support.notice.${n.kind}`, { subject: fileLabel(n.subject) }),
  );
  if (file.logs_from && logsStartLate(file, wantedFrom)) {
    said.push(t('support.logsLate', { from: formatScheduleTime(file.logs_from) }));
  }

  const device = file.device;
  if (device?.stopped) said.push(t(`support.device.stopped.${device.stopped}`));
  if (device && device.left_out > 0) {
    said.push(t('support.device.leftOutRows', { n: formatCount(device.left_out) }));
  }

  const download = () => {
    setBusy(true);
    setError(null);
    api
      .downloadSupportFile(file.id)
      .then(({ blob, filename }) => saveBlob(blob, filename ?? file.filename ?? 'yagra-support.tar.gz'))
      .catch((e: unknown) =>
        setError(
          e instanceof ApiError && e.status === 404
            ? t('support.failure.gone')
            : errMsg(e, t('support.failure.download')),
        ),
      )
      .finally(() => setBusy(false));
  };

  const submit = () => {
    setChecked(true);
    if (!addressOk(contact)) return;
    setBusy(true);
    setError(null);
    api
      .sendSupportFile(file.id, { public: isPublic, contact: contact.trim() || null })
      .then(onSent)
      .catch((e: unknown) =>
        setError(
          e instanceof ApiError && e.status === 404
            ? t('support.failure.gone')
            : errMsg(e, t('support.send.failure.internal')),
        ),
      )
      .finally(() => setBusy(false));
  };
  const trouble = error ?? (send?.failure ? t(`support.send.failure.${send.failure}`) : null);
  const sending = send?.state === 'sending';
  const sent = send?.state === 'sent';

  return (
    <Card
      title={t('support.contents')}
      footer={
        sending ? (
          <>
            <div className="sup-busy" role="status">
              <span>{t('support.send.sending')}</span>
              <ProgressBar value={null} label={t('support.send.sending')} />
            </div>
            <Button variant="outline" onClick={onBack}>
              {t('support.stop')}
            </Button>
          </>
        ) : (
          <>
            {trouble && <SaveNote tone="error">{trouble}</SaveNote>}
            {sent && !error && <SaveNote tone="ok">{t('support.send.sent')}</SaveNote>}
            <Button variant="outline" onClick={onBack}>
              {t('support.back')}
            </Button>
            <Button
              variant={canSend && !sent ? 'outline' : 'primary'}
              onClick={download}
              disabled={busy}
            >
              {t('support.download')}
            </Button>
            {canSend && !sent && (
              <Button variant="primary" onClick={submit} disabled={busy}>
                {t('support.send.action')}
              </Button>
            )}
          </>
        )
      }
    >
      <Stack gap={16}>
        {canSend && !sent && (
          <fieldset className="sup-set" disabled={sending || busy}>
            <Fields className="sup-fields">
              <FieldGroup label={t('support.send.readers')}>
                <Segmented
                  ariaLabel={t('support.send.readers')}
                  value={isPublic ? 'public' : 'developers'}
                  onChange={(v) => setPublic(v === 'public')}
                  options={[
                    { value: 'developers', label: t('support.send.developers') },
                    { value: 'public', label: t('support.send.public') },
                  ]}
                />
              </FieldGroup>
              {isPublic && file.text && <Published text={file.text} />}
              <Field
                label={t('support.send.contact')}
                error={checked && !addressOk(contact) ? t('support.send.contactBad') : null}
              >
                <TextInput
                  type="email"
                  value={contact}
                  onChange={(e) => setContact(e.target.value)}
                  placeholder="user@example.com"
                />
              </Field>
            </Fields>
          </fieldset>
        )}
        <Facts
          layout="inline"
          items={[
            { label: t('support.receipt'), value: file.receipt },
            { label: t('support.filename'), value: file.filename },
            { label: t('support.size'), value: formatBytes(file.bytes ?? null) },
            ...(device
              ? [{ label: t('support.device.read'), value: t('support.device.rows', { n: formatCount(device.rows) }) }]
              : []),
          ]}
        />
        {device && !device.wide && (
          <div>
            <Button variant="outline" onClick={onWider}>
              {t('support.device.wider')}
            </Button>
          </div>
        )}
        <div className="sup-list">
          {sectionRows(file.contents).map((r) => {
            const holds = SECTION_HOLDS[r.section];
            return (
              <details className="sup-row" key={r.section}>
                <summary>
                  <ChevronDownIcon />
                  <span className="sup-name">{t(`support.section.${r.section}`)}</span>
                  {holds && <Badge>{t(`support.holds.${holds}`)}</Badge>}
                  <span className="sup-size">{formatBytes(r.bytes)}</span>
                </summary>
                <ul>
                  {r.files.map((f) => (
                    <li key={f.path}>{fileLabel(f.path)}</li>
                  ))}
                </ul>
              </details>
            );
          })}
        </div>
        {said.length > 0 && (
          <Callout tone="warning" className="sup-notices">
            {said.map((s) => (
              <p key={s}>{s}</p>
            ))}
          </Callout>
        )}
        <Facts items={[{ label: t('support.leftOut'), value: t(device ? 'support.leftOutDevice' : 'support.leftOutProblem') }]} />
      </Stack>
    </Card>
  );
}
