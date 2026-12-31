// SPDX-License-Identifier: AGPL-3.0-only
// The steps of Settings ▸ Support after the file is made (ADR-300 decisions 20-24): what is in it,
// then sending it - which is offered only once the person has the file themselves, and only on their
// word that they looked - and what became of it.

import { useEffect, useRef, useState } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { Stack } from '../components/ui/Page';
import { Card } from '../components/ui/Card';
import { CheckField, Fields, FieldGroup, SaveNote } from '../components/ui/FormLayout';
import { Field, TextArea, TextInput } from '../components/ui/Field';
import { Button } from '../components/ui/Button';
import { Badge } from '../components/ui/Badge';
import { Callout } from '../components/ui/Section';
import { Facts } from '../components/ui/Facts';
import { ProgressBar } from '../components/ui/ProgressBar';
import { CheckIcon, ChevronDownIcon, OpenOutsideIcon, SendIcon } from '../components/ui/icons';
import { Segmented } from '../components/ui/Segmented';
import '../components/ui/ScreenLink.css';
import { api, ApiError, errMsg } from '../services/api';
import { saveBlob } from '../lib/download';
import { useCopy } from '../lib/useCopy';
import { formatBytes, formatCount, formatScheduleTime } from '../lib/format';
import type { SupportFile } from '../types/api';
import {
  addressOk,
  BODY_MAX,
  FILE_KEYS,
  GITHUB_DEVICE_URL,
  logsStartLate,
  SECTION_HOLDS,
  sectionRows,
  TITLE_MAX,
} from './supportFile';

/** Give this a `key` of the file's id: an agreement is about one file and not about the next. */
export function SupportReview({
  file,
  canSend,
  onFile,
  wantedFrom,
  onBack,
  onWider,
  onFresh,
}: {
  file: SupportFile;
  canSend: boolean;
  /** The file as core has it now. */
  onFile: (file: SupportFile) => void;
  wantedFrom: number | null;
  onBack: () => void;
  /** Read the device again, over a wider range. */
  onWider: () => void;
  onFresh: () => void;
}) {
  const { t } = useTranslation('system');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [isPublic, setPublic] = useState(false);
  const words = file.text?.body !== file.text?.title ? (file.text?.body ?? '') : '';
  const [title, setTitle] = useState(file.text?.title ?? '');
  const [body, setBody] = useState(words);
  /** Published with their own GitHub account, not by the developers. */
  const [own, setOwn] = useState(true);
  const [contact, setContact] = useState('');
  const [looked, setLooked] = useState(false);
  const [agreed, setAgreed] = useState(false);
  /** How often Send was pressed: nothing is called wrong before the first time. */
  const [tries, setTries] = useState(0);
  const form = useRef<HTMLFieldSetElement>(null);
  useEffect(() => {
    if (tries > 0) form.current?.querySelector('.field-error')?.scrollIntoView({ block: 'center' });
  }, [tries]);

  const send = file.send;
  const sending = send?.state === 'sending';
  const sent = send?.state === 'sent';
  const allowed = file.github?.state === 'allowed';
  const issue = file.issue;
  const device = file.device;
  const errors = {
    contact: addressOk(contact) ? null : t('support.send.contactBad'),
    title: isPublic && title.trim() === '' ? t('support.enter') : null,
    github: isPublic && own && !allowed ? t('support.send.permission.missing') : null,
    looked: looked ? null : t('support.send.lookedMissing'),
    agreed: agreed ? null : t('support.send.agreedMissing'),
  };
  const said = (f: keyof typeof errors) => (tries > 0 ? errors[f] : null);

  const failed = (fallback: string) => (e: unknown) => {
    const code = e instanceof ApiError ? e.code : null;
    if (e instanceof ApiError && e.status === 404) setError(t('support.failure.gone'));
    else if (code === 'text_holds_secret') setError(t('support.send.secret'));
    else if (code === 'github_unreachable') setError(t('support.send.permission.unreachable'));
    else if (code === 'github_not_allowed') setError(t('support.send.permission.missing'));
    else setError(errMsg(e, fallback));
  };
  const download = () => {
    setBusy(true);
    setError(null);
    api
      .downloadSupportFile(file.id)
      .then(({ blob, filename }) => {
        saveBlob(blob, filename ?? file.filename ?? 'yagra-support.tar.gz');
        onFile({ ...file, downloaded: true });
      })
      .catch(failed(t('support.failure.download')))
      .finally(() => setBusy(false));
  };
  /** `took`: whether the file says that the request got through. Its answer can be lost on the way
   *  while core does what was asked, and offering to send again would then be wrong. */
  const run = (
    what: Promise<SupportFile>,
    fallback: string,
    took: (now: SupportFile) => boolean,
  ) => {
    setBusy(true);
    setError(null);
    what
      .then(onFile)
      .catch(async (e: unknown) => {
        const now =
          e instanceof ApiError && e.status === 404
            ? null
            : await api.getSupportFile(file.id).catch(() => null);
        if (now && took(now)) onFile(now);
        else failed(fallback)(e);
      })
      .finally(() => setBusy(false));
  };
  const allow = () =>
    run(
      api.askSupportGithub(file.id),
      t('support.send.permission.refused'),
      (now) => now.github?.state === 'waiting' || now.github?.state === 'allowed',
    );
  /** What was allowed is not kept for somebody who no longer wants it. */
  const forget = () => {
    if (!file.github) return;
    onFile({ ...file, github: null });
    // Nothing to tell: core drops it with the file at the latest.
    api.dropSupportGithub(file.id).catch(() => undefined);
  };
  const submit = () => {
    setTries((n) => n + 1);
    if (Object.values(errors).some((e) => e !== null)) return;
    run(
      api.sendSupportFile(file.id, {
        public: isPublic
          ? { title: title.trim(), body: body.trim(), publisher: own ? 'sender' : 'developers' }
          : null,
        contact: contact.trim() || null,
      }),
      t('support.send.failure.internal'),
      (now) => now.send?.state === 'sending' || now.send?.state === 'sent',
    );
  };
  const trouble = error ?? (send?.failure ? t(`support.send.failure.${send.failure}`) : null);

  const why = issue?.failure ? t(`support.send.issueFailure.${issue.failure}`) : null;
  const permission = (
    <Permission
      file={file}
      error={sent ? why : said('github')}
      busy={busy}
      onAsk={allow}
      onForget={forget}
    />
  );

  if (sent) {
    const posting = issue?.state === 'posting';
    // While there is no permission, the field that asks for it says why.
    const note = error ?? (allowed && issue?.failure !== 'expired' ? why : null);
    return (
      <Card
        footer={
          <>
            {note && <SaveNote tone="error">{note}</SaveNote>}
            {why && allowed && (
              <Button
                variant="outline"
                onClick={() =>
                  run(
                    api.postSupportIssue(file.id),
                    t('support.send.issueFailure.unreachable'),
                    (now) => now.issue?.state === 'posting' || !!now.issue?.url,
                  )
                }
                disabled={busy}
              >
                {t('support.send.postAgain')}
              </Button>
            )}
            <Button variant="outline" onClick={download} disabled={busy}>
              {t('support.download')}
            </Button>
            <Button variant="outline" onClick={onFresh} disabled={posting}>
              {t('support.send.again')}
            </Button>
          </>
        }
      >
        <Stack gap={16}>
          <p className="sup-done" role="status">
            <CheckIcon />
            <span>{t('support.send.sent')}</span>
          </p>
          <Facts
            items={[
              { label: t('support.receipt'), value: file.receipt },
              {
                label: t('support.requests.public'),
                value: issue ? (
                  issue.url ? (
                    <a className="screen-link" href={issue.url} target="_blank" rel="noopener noreferrer">
                      {`#${issue.number}`}
                    </a>
                  ) : (
                    t(posting ? 'support.send.posting' : 'support.send.notPosted')
                  )
                ) : (
                  t(isPublic ? 'support.requests.publicWaiting' : 'support.requests.publicNo')
                ),
              },
              ...(contact.trim()
                ? [{ label: t('support.send.contactSent'), value: contact.trim() }]
                : []),
            ]}
          />
          {why && <Fields className="sup-fields">{permission}</Fields>}
        </Stack>
      </Card>
    );
  }

  const last = canSend && file.downloaded;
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
            <Button variant="outline" onClick={onBack} disabled={busy}>
              {t('support.back')}
            </Button>
            {last ? (
              <Button variant="primary" onClick={submit} disabled={busy}>
                <SendIcon />
                {t('support.send.action')}
              </Button>
            ) : (
              <Button variant={canSend ? 'next' : 'primary'} onClick={download} disabled={busy}>
                {t(canSend ? 'support.downloadNext' : 'support.download')}
              </Button>
            )}
          </>
        )
      }
    >
      <Stack gap={16}>
        <Facts
          layout="inline"
          items={[
            { label: t('support.receipt'), value: file.receipt },
            {
              label: t('support.filename'),
              value: last ? (
                <button type="button" className="sup-link" onClick={download} disabled={busy}>
                  {file.filename}
                </button>
              ) : (
                file.filename
              ),
            },
            { label: t('support.size'), value: formatBytes(file.bytes ?? null) },
            ...(device
              ? [
                  {
                    label: t('support.device.read'),
                    value: t('support.device.rows', { n: formatCount(device.rows) }),
                  },
                ]
              : []),
          ]}
        />
        {device && !device.wide && (
          <div>
            <Button variant="outline" onClick={onWider} disabled={sending || busy}>
              {t('support.device.wider')}
            </Button>
          </div>
        )}
        <Contents file={file} wantedFrom={wantedFrom} />
        <Callout tone="warning">
          <p>
            <strong>{t('support.look.title')}</strong>
          </p>
          {canSend && <p>{t('support.look.why')}</p>}
        </Callout>
        {last && (
          <fieldset className="sup-set sup-send" disabled={sending || busy} ref={form}>
            <Fields className="sup-fields">
              <Field label={t('support.send.contact')} error={said('contact')}>
                <TextInput
                  type="email"
                  value={contact}
                  onChange={(e) => setContact(e.target.value)}
                  placeholder="user@example.com"
                />
              </Field>
              <p className="sup-about">{t('support.send.contactHow')}</p>
              <Callout tone="critical">
                <p>
                  <strong>{t('support.send.warnTitle')}</strong>
                </p>
                <p>{t(`support.send.warn.${file.kind}`)}</p>
              </Callout>
              <CheckField
                checked={looked}
                onChange={setLooked}
                label={t('support.send.looked')}
                required
                error={said('looked')}
              />
              <CheckField
                checked={agreed}
                onChange={setAgreed}
                label={t('support.send.agreed')}
                required
                error={said('agreed')}
              />
              {file.text && (
                <CheckField
                  checked={isPublic}
                  onChange={(on) => {
                    setPublic(on);
                    if (!on) forget();
                  }}
                  label={t('support.send.public')}
                  detail={
                    <>
                      {t(`support.send.publicWhy.${file.kind}`)}
                      <br />
                      {t('support.send.publicNever')}
                    </>
                  }
                />
              )}
              {file.text && isPublic && (
                <>
                  <FieldGroup label={t('support.send.publisher')}>
                    <Segmented
                      ariaLabel={t('support.send.publisher')}
                      value={own ? 'sender' : 'developers'}
                      onChange={(v) => {
                        setOwn(v === 'sender');
                        if (v !== 'sender') forget();
                      }}
                      options={[
                        { value: 'sender', label: t('support.send.publisherSender') },
                        { value: 'developers', label: t('support.send.publisherDevelopers') },
                      ]}
                    />
                  </FieldGroup>
                  {own && permission}
                  {(!own || allowed) && (
                    <p className="sup-about">
                      {t(own ? 'support.send.ownHow' : 'support.send.publicHow')}
                    </p>
                  )}
                  <FieldGroup label={t('support.send.published')}>
                    <div className="sup-published">
                      <Field label={t('support.send.title')} required error={said('title')}>
                        <TextInput
                          value={title}
                          maxLength={TITLE_MAX}
                          onChange={(e) => setTitle(e.target.value)}
                        />
                      </Field>
                      {words !== '' && (
                        <Field label={t('support.send.body')}>
                          <TextArea
                            className="sup-what"
                            rows={4}
                            value={body}
                            maxLength={BODY_MAX}
                            onChange={(e) => setBody(e.target.value)}
                          />
                        </Field>
                      )}
                      <Facts
                        items={file.text.facts.map((f) => ({ label: f.name, value: f.value }))}
                      />
                    </div>
                  </FieldGroup>
                </>
              )}
            </Fields>
          </fieldset>
        )}
      </Stack>
    </Card>
  );
}

/** The person's agreement on GitHub: asked for, waited for, and then the account that gave it. */
function Permission({
  file,
  error,
  busy,
  onAsk,
  onForget,
}: {
  file: SupportFile;
  error: string | null;
  busy: boolean;
  onAsk: () => void;
  onForget: () => void;
}) {
  const { t } = useTranslation('system');
  const { copied, copy } = useCopy();
  const github = file.github;
  const code = github?.user_code;
  if (github?.state === 'allowed') {
    return (
      <FieldGroup label={t('support.send.account')}>
        <div className="sup-account">
          <span>{github.account}</span>
          <button type="button" className="sup-link" onClick={onForget}>
            {t('support.send.accountChange')}
          </button>
        </div>
      </FieldGroup>
    );
  }
  if (code) {
    return (
      <FieldGroup label={t('support.send.code')}>
        <div className="sup-account">
          <code>{code}</code>
          <Button variant="outline" onClick={() => copy(code)}>
            {t(copied ? 'support.send.copied' : 'support.send.copy')}
          </Button>
          <Button
            variant="outline"
            onClick={() => window.open(GITHUB_DEVICE_URL, '_blank', 'noopener,noreferrer')}
          >
            {t('support.send.openGithub')}
            <OpenOutsideIcon />
          </Button>
        </div>
        <div className="sup-account">
          <span role="status">{t('support.send.waiting')}</span>
          <Button variant="outline" onClick={onForget}>
            {t('support.stop')}
          </Button>
        </div>
        <ProgressBar value={null} label={t('support.send.waiting')} />
      </FieldGroup>
    );
  }
  const why = github?.failure ? t(`support.send.permission.${github.failure}`) : error;
  return (
    <FieldGroup label={t('support.send.account')}>
      <div>
        <Button variant="outline" onClick={onAsk} disabled={busy}>
          {t('support.send.allow')}
        </Button>
      </div>
      {why && (
        <p className="field-error" role="alert">
          {why}
        </p>
      )}
    </FieldGroup>
  );
}

/** What the file holds, what did not get into it, and what never does. */
function Contents({ file, wantedFrom }: { file: SupportFile; wantedFrom: number | null }) {
  const { t } = useTranslation('system');
  const device = file.device;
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
  if (device?.stopped) said.push(t(`support.device.stopped.${device.stopped}`));
  if (device && device.left_out > 0) {
    said.push(t('support.device.leftOutRows', { n: formatCount(device.left_out) }));
  }
  return (
    <>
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
      <Facts
        items={[
          {
            label: t('support.leftOut'),
            value: t(device ? 'support.leftOutDevice' : 'support.leftOutProblem'),
          },
        ]}
      />
    </>
  );
}

/** The first place the words "support bundle" appear. */
export function AboutBundle({ kind }: { kind: SupportFile['kind'] }) {
  const { t } = useTranslation('system');
  return (
    <p className="sup-about">
      <Trans t={t} i18nKey={`support.about.${kind}`} components={{ b: <strong /> }} />
    </p>
  );
}
