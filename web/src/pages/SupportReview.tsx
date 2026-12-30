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
import { CheckIcon, ChevronDownIcon, SendIcon } from '../components/ui/icons';
import { api, ApiError, errMsg } from '../services/api';
import { saveBlob } from '../lib/download';
import { formatBytes, formatCount, formatScheduleTime } from '../lib/format';
import type { SupportFile } from '../types/api';
import {
  addressOk,
  BODY_MAX,
  FILE_KEYS,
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
  const device = file.device;
  const errors = {
    contact: addressOk(contact) ? null : t('support.send.contactBad'),
    title: isPublic && title.trim() === '' ? t('support.enter') : null,
    looked: looked ? null : t('support.send.lookedMissing'),
    agreed: agreed ? null : t('support.send.agreedMissing'),
  };
  const said = (f: keyof typeof errors) => (tries > 0 ? errors[f] : null);

  const failed = (fallback: string) => (e: unknown) => {
    const code = e instanceof ApiError ? e.code : null;
    if (e instanceof ApiError && e.status === 404) setError(t('support.failure.gone'));
    else if (code === 'text_holds_secret') setError(t('support.send.secret'));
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
  const submit = () => {
    setTries((n) => n + 1);
    if (Object.values(errors).some((e) => e !== null)) return;
    setBusy(true);
    setError(null);
    api
      .sendSupportFile(file.id, {
        public: isPublic ? { title: title.trim(), body: body.trim() } : null,
        contact: contact.trim() || null,
      })
      .then(onFile)
      .catch(failed(t('support.send.failure.internal')))
      .finally(() => setBusy(false));
  };
  const trouble = error ?? (send?.failure ? t(`support.send.failure.${send.failure}`) : null);

  if (sent) {
    return (
      <Card
        footer={
          <>
            {trouble && <SaveNote tone="error">{trouble}</SaveNote>}
            <Button variant="outline" onClick={download} disabled={busy}>
              {t('support.download')}
            </Button>
            <Button variant="outline" onClick={onFresh}>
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
                value: t(isPublic ? 'support.requests.publicWaiting' : 'support.requests.publicNo'),
              },
              ...(contact.trim()
                ? [{ label: t('support.send.contactSent'), value: contact.trim() }]
                : []),
            ]}
          />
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
                  onChange={setPublic}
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
                  <p className="sup-about">{t('support.send.publicHow')}</p>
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
