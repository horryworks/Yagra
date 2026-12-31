// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Support (ADR-297, ADR-300). Asks what is wanted, one question at a time. A problem or a
// device makes one file to send to the developers: its contents are shown, it is downloaded, and only
// then can it be sent. A feature or a question is posted on GitHub by the person who asks.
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
import { Page } from '../components/ui/Page';
import { Card } from '../components/ui/Card';
import { Fields, SaveNote } from '../components/ui/FormLayout';
import { Button } from '../components/ui/Button';
import { ProgressBar } from '../components/ui/ProgressBar';
import { PermissionHint } from '../components/ui/PermissionHint';
import { StepBar } from '../components/ui/Steps';
import { OpenOutsideIcon } from '../components/ui/icons';
import { useEntityNames } from '../components/ui/entityNames';
import { useCan } from '../store';
import { api, ApiError, errMsg } from '../services/api';
import { createReadGate, pollWhileVisible } from '../lib/sharedPoll';
import { displayTimeZone } from '../lib/timeZone';
import { formatCount } from '../lib/format';
import type { SupportFile, SupportFileRequest, SupportRequests } from '../types/api';
import { Choice, DeviceForm, GithubForm, ProblemForm } from './SupportForms';
import { AboutBundle, SupportReview } from './SupportReview';
import { SupportRequestList } from './SupportRequestList';
import {
  deviceErrors,
  deviceRequest,
  EMPTY_DEVICE,
  EMPTY_GITHUB,
  GITHUB_FIELDS,
  githubForm,
  githubFormFits,
  isMoving,
  logsWantedFrom,
  makesFile,
  nowS,
  problemErrors,
  problemRequest,
  problemRouted,
  PROGRESS_POLL_MS,
  SUPPORT_TOPICS,
  withKnown,
  withNode,
  type DeviceDraft,
  type GithubDraft,
  type ProblemDraft,
  type SupportTopic,
} from './supportFile';
import './SupportBundlePage.css';

export function SupportBundlePage() {
  const { t } = useTranslation('nav');
  /** Counts the requests made here, so that a new one starts from nothing. */
  const [nth, setNth] = useState(0);
  const [params] = useSearchParams();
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
        <SupportWizard
          key={nth}
          // The node a link named is the first request's, not the next one's.
          opened={nth === 0 ? params.get('node') : null}
          onFresh={() => setNth((n) => n + 1)}
        />
      ) : (
        <Card>
          <PermissionHint permission={missing} />
        </Card>
      )}
    </Page>
  );
}

function SupportWizard({ opened, onFresh }: { opened: string | null; onFresh: () => void }) {
  const { t, i18n } = useTranslation('system');
  const { nodeName } = useEntityNames();
  const [topic, setTopic] = useState<SupportTopic | ''>('');
  const [device, setDevice] = useState<DeviceDraft>(EMPTY_DEVICE);
  const [draft, setDraft] = useState<ProblemDraft>(() => ({
    area: '',
    what: '',
    since: '',
    where: opened ? 'node' : '',
    node: opened ? { id: opened, name: '' } : null,
  }));
  const [github, setGithub] = useState<GithubDraft>(EMPTY_GITHUB);
  /** Set by the first press of the button: errors are not shown on a form nobody has sent. */
  const [tried, setTried] = useState(false);
  const [file, setFile] = useState<SupportFile | null>(null);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The moment the logs of the file being made were asked from. */
  const wanted = useRef<number | null>(null);

  /** Choose a node nobody picked from the list, if it is a device: only those can be read. What
   *  Yagra knows it to be is filled in, unless something was typed meanwhile. */
  const choice = useRef(0);
  const chooseDevice = useCallback((id: string) => {
    const mine = ++choice.current;
    api
      .getNode(id)
      .then((n) => {
        setDraft((d) => (d.node?.id === n.id ? { ...d, node: { id: n.id, name: n.name } } : d));
        // Another one was chosen, or this one cleared, while it was read.
        if (n.kind !== 'device' || mine !== choice.current) return;
        setDevice((d) => withKnown(d, n));
      })
      // Left empty: the form asks for what is missing.
      .catch(() => undefined);
  }, []);
  useEffect(() => {
    if (opened) chooseDevice(opened);
  }, [opened, chooseDevice]);

  /** Only a deployment that says so may not send; one that has not answered refuses the request
   *  itself. */
  const [requests, setRequests] = useState<SupportRequests | null>(null);
  const canSend = requests?.can_send ?? true;
  const arrived = file?.send?.state === 'sent';
  /** The issue is posted after the request has arrived, so its address is news to the list. */
  const issueUrl = file?.issue?.url;
  useEffect(() => {
    let cancelled = false;
    api
      .listSupportRequests()
      .then((next) => !cancelled && setRequests(next))
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [arrived, issueUrl]);
  const sentBefore = canSend && !!requests && requests.items.length > 0 && (
    <SupportRequestList items={requests.items} />
  );

  const making = file?.state === 'making' ? file.id : null;
  /** The file whose state changes without this screen. */
  const moving = file && isMoving(file) ? file.id : null;
  useEffect(() => {
    if (moving === null) return undefined;
    let gone = false;
    const gate = createReadGate();
    const ask = () => {
      if (gate.busy()) return;
      const done = gate.begin();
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
        })
        .finally(done);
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
    if (topic === 'device') {
      if (Object.keys(deviceErrors(device)).length > 0) return;
      send(deviceRequest(device, false, client()));
      return;
    }
    const now = nowS();
    if (Object.keys(problemErrors(draft, now)).length > 0) return;
    wanted.current = logsWantedFrom(draft.since, now);
    send(problemRequest(draft, client()));
  };

  const post = () => {
    if (topic === '' || makesFile(topic)) return;
    setTried(true);
    setError(null);
    if (GITHUB_FIELDS[topic].some((f) => github[f].trim() === '')) return;
    const url = githubForm(topic, github, __APP_VERSION__);
    if (githubFormFits(url)) window.open(url, '_blank', 'noopener,noreferrer');
    else setError(t('support.github.tooLong'));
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

  const ready = file?.state === 'ready' ? file : null;
  const steps = canSend ? ['input', 'check', 'send'] : ['input', 'download'];
  const at = !ready ? 0 : ready.send?.state === 'sent' ? steps.length : canSend && ready.downloaded ? 2 : 1;
  /** A step starts at its top, however far down the button that led to it was. */
  const bar = useRef<HTMLDivElement>(null);
  const page = ready ? (arrived ? 'sent' : ready.id) : 'form';
  const shown = useRef(page);
  useEffect(() => {
    if (shown.current === page) return;
    shown.current = page;
    bar.current?.scrollIntoView({ block: 'nearest' });
  }, [page]);
  const stepBar = makesFile(topic) && (
    <div ref={bar}>
      <StepBar
        label={t('support.steps.label')}
        steps={steps.map((s) => t(`support.steps.${s}`))}
        at={at}
      />
    </div>
  );

  if (ready) {
    return (
      <>
        {stepBar}
        <SupportReview
          key={ready.id}
          file={ready}
          canSend={canSend}
          onFile={setFile}
          wantedFrom={ready.kind === 'problem' ? wanted.current : null}
          onBack={discard}
          onWider={() => send(deviceRequest(device, true, client()))}
          onFresh={() => {
            discard();
            onFresh();
          }}
        />
        {sentBefore}
      </>
    );
  }
  const busy = starting || making !== null;
  const routed = topic === 'problem' ? problemRouted(draft) : topic === 'device' && !!device.node;
  const labelOf = (node: { id: string; name: string } | null) =>
    node ? node.name || nodeName(node.id) : undefined;
  const footer = busy ? (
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
  ) : routed ? (
    <>
      {error && <SaveNote tone="error">{error}</SaveNote>}
      <Button variant="next" onClick={make}>
        {t('support.make')}
      </Button>
    </>
  ) : topic === 'feature' || topic === 'question' ? (
    <>
      {error && <SaveNote tone="error">{error}</SaveNote>}
      <Button variant="primary" onClick={post}>
        {t('support.github.post')}
        <OpenOutsideIcon />
      </Button>
    </>
  ) : undefined;
  return (
    <>
      {stepBar}
      <Card footer={footer}>
        <fieldset className="sup-set" disabled={busy}>
          <Fields className="sup-fields">
            <Choice
              label={t('support.topic.label')}
              value={topic}
              onChange={(next) => {
                setTopic(next);
                setTried(false);
                setError(null);
              }}
              options={SUPPORT_TOPICS.map((k) => ({ value: k, label: t(`support.topic.${k}`) }))}
            />
            {topic === 'problem' && (
              <ProblemForm
                draft={draft}
                tried={tried}
                nodeLabel={labelOf(draft.node)}
                onChange={(patch) => setDraft((d) => ({ ...d, ...patch }))}
              />
            )}
            {topic === 'device' && (
              <DeviceForm
                draft={device}
                tried={tried}
                nodeLabel={labelOf(device.node)}
                onChange={(patch) => setDevice((d) => ({ ...d, ...patch }))}
                onNode={(node) => {
                  // What went wrong was about the node chosen before.
                  setError(null);
                  setDevice((d) => withNode(d, node));
                  if (node) chooseDevice(node.id);
                  else choice.current += 1;
                }}
                onAdded={(id) => {
                  setError(null);
                  setDevice((d) => withNode(d, null));
                  chooseDevice(id);
                }}
              />
            )}
            {(topic === 'feature' || topic === 'question') && (
              <GithubForm
                topic={topic}
                draft={github}
                tried={tried}
                onChange={(patch) => setGithub((d) => ({ ...d, ...patch }))}
              />
            )}
            {routed && makesFile(topic) && <AboutBundle kind={topic} />}
          </Fields>
        </fieldset>
      </Card>
      {sentBefore}
    </>
  );
}
