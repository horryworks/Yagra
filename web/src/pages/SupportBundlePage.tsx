// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Support (ADR-297; the support bundle's screen before it). Makes one file to send to
// the developers, shows what is in it, and only then downloads it.
//
// Core makes the file and holds it for thirty minutes; this screen starts it, asks how far it is
// once a second, and can stop it. The form stays filled in behind the result, so going back is not
// starting over.
//
// Shown only to a caller core will accept: the endpoints demand three permissions, and the screen
// asks for each so that it can name the one that is missing.

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router-dom';
import { PageHeader } from '../components/ui/PageHeader';
import { Page, Stack } from '../components/ui/Page';
import { Card } from '../components/ui/Card';
import { Fields, FieldGroup, SaveNote } from '../components/ui/FormLayout';
import { Field, RequiredMark, TextArea } from '../components/ui/Field';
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
import { useCan } from '../store';
import { api, ApiError, errMsg } from '../services/api';
import { pollWhileVisible } from '../lib/sharedPoll';
import { saveBlob } from '../lib/download';
import { formatBytes, formatScheduleTime, unixToLocalInput } from '../lib/format';
import type { SupportFile } from '../types/api';
import {
  FILE_KEYS,
  isoOf,
  logsStartLate,
  logsWantedFrom,
  nowS,
  problemErrors,
  problemRequest,
  PROGRESS_POLL_MS,
  SECTION_HOLDS,
  sectionRows,
  type ProblemDraft,
  type ProblemField,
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

  const making = file?.state === 'making' ? file.id : null;
  useEffect(() => {
    if (making === null) return undefined;
    let gone = false;
    const ask = () => {
      api
        .getSupportFile(making)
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
  }, [making, t]);

  const make = () => {
    setTried(true);
    setError(null);
    const now = nowS();
    if (Object.keys(problemErrors(draft, now)).length > 0) return;
    const body = problemRequest(draft, {
      userAgent: navigator.userAgent,
      language: i18n.language,
      version: __APP_VERSION__,
    });
    if (!body) return;
    wanted.current = logsWantedFrom(draft.since, now);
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
    return <Result file={file} wantedFrom={wanted.current} onBack={discard} />;
  }
  const busy = starting || making !== null;
  const errors = tried ? problemErrors(draft, nowS()) : {};
  return (
    <Card
      footer={
        busy ? (
          <>
            <div className="sup-busy" role="status">
              <span>{t(`support.step.${file?.step ?? 'collecting'}`)}</span>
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
        <ProblemForm
          draft={draft}
          errors={errors}
          nodeLabel={draft.node ? draft.node.name || nodeName(draft.node.id) : undefined}
          onChange={(patch) => setDraft((d) => ({ ...d, ...patch }))}
        />
      </fieldset>
    </Card>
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

function Result({
  file,
  wantedFrom,
  onBack,
}: {
  file: SupportFile;
  wantedFrom: number | null;
  onBack: () => void;
}) {
  const { t } = useTranslation('system');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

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

  return (
    <Card
      title={t('support.contents')}
      footer={
        <>
          {error && <SaveNote tone="error">{error}</SaveNote>}
          <Button variant="outline" onClick={onBack}>
            {t('support.back')}
          </Button>
          <Button variant="primary" onClick={download} disabled={busy}>
            {t('support.download')}
          </Button>
        </>
      }
    >
      <Stack gap={16}>
        <Facts
          layout="inline"
          items={[
            { label: t('support.receipt'), value: file.receipt },
            { label: t('support.filename'), value: file.filename },
            { label: t('support.size'), value: formatBytes(file.bytes ?? null) },
          ]}
        />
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
        <Facts items={[{ label: t('support.leftOut'), value: t('support.leftOutProblem') }]} />
      </Stack>
    </Card>
  );
}
