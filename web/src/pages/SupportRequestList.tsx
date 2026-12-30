// SPDX-License-Identifier: AGPL-3.0-only
// The requests sent to the developers from here, and what was said about each (ADR-300).
//
// Core asks the developers' server only when a row asks core, so a row does that when it appears
// and never again by itself. Rows beyond the first few appear when asked for, for the same reason.

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Card } from '../components/ui/Card';
import { Stack } from '../components/ui/Page';
import { Field, TextArea } from '../components/ui/Field';
import { Button } from '../components/ui/Button';
import { ClippedText } from '../components/ui/ClippedText';
import { Badge } from '../components/ui/Badge';
import { Facts } from '../components/ui/Facts';
import { SaveNote } from '../components/ui/FormLayout';
import '../components/ui/ScreenLink.css';
import { ChevronDownIcon } from '../components/ui/icons';
import { api } from '../services/api';
import { formatScheduleTime } from '../lib/format';
import type { SupportConversation, SupportMessage, SupportRequestRow } from '../types/api';
import { answered, isPosted, talkFailure, threadOf, WHAT_MAX, type TalkFailure } from './supportFile';

const FIRST = 10;

export function SupportRequestList({ items }: { items: readonly SupportRequestRow[] }) {
  const { t } = useTranslation('system');
  const [all, setAll] = useState(false);
  const shown = all ? items : items.slice(0, FIRST);
  return (
    <Card
      title={t('support.requests.title')}
      footer={
        shown.length < items.length ? (
          <Button variant="outline" onClick={() => setAll(true)}>
            {t('support.requests.all', { n: items.length })}
          </Button>
        ) : undefined
      }
    >
      <div className="sup-list">
        {shown.map((r) => (
          <Request key={r.id} request={r} />
        ))}
      </div>
    </Card>
  );
}

function Request({ request }: { request: SupportRequestRow }) {
  const { t } = useTranslation('system');
  const [talk, setTalk] = useState<SupportConversation | null>(null);
  const [trouble, setTrouble] = useState<TalkFailure | null>(null);
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);

  const ask = useCallback(() => {
    setTrouble(null);
    api
      .getSupportConversation(request.id)
      .then(setTalk)
      .catch((e: unknown) => setTrouble(talkFailure(e)));
  }, [request.id]);
  useEffect(ask, [ask]);

  const say = () => {
    setSending(true);
    setTrouble(null);
    api
      .addSupportMessage(request.id, text.trim())
      .then((next) => {
        setTalk(next);
        setText('');
      })
      .catch((e: unknown) => setTrouble(talkFailure(e)))
      .finally(() => setSending(false));
  };

  // One its sender published is not known to the developers' server.
  const url = request.issue_url ?? talk?.public_url;
  const last = talk && (talk.messages.at(-1)?.at ?? request.created_at);
  return (
    <details className="sup-row sup-ticket">
      <summary>
        <ChevronDownIcon />
        <ClippedText className="sup-title" text={request.title} />
        {talk && (
          <Badge tone={answered(talk) ? 'info' : 'neutral'}>
            {t(answered(talk) ? 'support.requests.answered' : 'support.requests.waiting')}
          </Badge>
        )}
        {!talk && trouble && <Badge tone="warning">{t('support.requests.unknown')}</Badge>}
        <span className="sup-under">
          {request.receipt} · {t(`support.kind.${request.kind}`)}
          {last && (
            <>
              {' · '}
              <span className="sup-when">
                {t('support.requests.last')} {formatScheduleTime(last)}
              </span>
            </>
          )}
        </span>
      </summary>
      <Stack gap={16} className="sup-talk">
        <Facts
          layout="inline"
          className="sup-facts"
          items={[
            { label: t('support.requests.by'), value: request.created_by },
            { label: t('support.requests.at'), value: formatScheduleTime(request.created_at) },
            ...(request.file_sent
              ? []
              : [{ label: t('support.requests.file'), value: t('support.requests.fileLost') }]),
            ...(url || (talk && talk.public !== 'no')
              ? [
                  {
                    label: t('support.requests.public'),
                    value: url ? (
                      <a className="screen-link" href={url} target="_blank" rel="noopener noreferrer">
                        {t('support.requests.publicOpen')}
                      </a>
                    ) : (
                      t('support.requests.publicWaiting')
                    ),
                  },
                ]
              : []),
          ]}
        />
        {trouble && <SaveNote tone="error">{t(`support.requests.failure.${trouble}`)}</SaveNote>}
        {talk ? (
          <Stack gap={8}>
            <Field label={t('support.requests.message')}>
              <TextArea
                className="sup-what"
                rows={3}
                value={text}
                maxLength={WHAT_MAX}
                disabled={sending}
                onChange={(e) => setText(e.target.value)}
              />
            </Field>
            <div className="sup-say">
              <Button variant="primary" onClick={say} disabled={sending || text.trim() === ''}>
                {t('support.requests.say')}
              </Button>
            </div>
          </Stack>
        ) : (
          trouble && (
            <div>
              <Button variant="outline" onClick={ask}>
                {t('support.requests.again')}
              </Button>
            </div>
          )
        )}
        <Thread request={request} said={talk?.messages ?? []} />
      </Stack>
    </details>
  );
}

/** Newest first, with what was asked at the end. A long one shows its two ends. */
function Thread({ request, said }: { request: SupportRequestRow; said: readonly SupportMessage[] }) {
  const { t } = useTranslation('system');
  const [all, setAll] = useState(false);
  const posted = said.find((m) => isPosted(m, request.issue_url));
  const { newest, between, rest } = threadOf(said.filter((m) => m !== posted));
  const card = (m: SupportMessage) => <Said key={m.id} sender={m.sender} at={m.at} text={m.text} />;
  return (
    <Stack gap={12}>
      {newest.map(card)}
      {between > 0 && (
        <Fold open={all} onClick={() => setAll(!all)}>
          {all ? t('support.requests.less') : t('support.requests.between', { n: between })}
        </Fold>
      )}
      {(all || between === 0) && rest.map(card)}
      {posted && (
        <p className="sup-event">
          {t('support.requests.posted')} · {formatScheduleTime(posted.at)}
        </p>
      )}
      {request.body && <Said sender="user" at={request.created_at} text={request.body} />}
    </Stack>
  );
}

function Fold({ open, onClick, children }: { open: boolean; onClick: () => void; children: string }) {
  return (
    <Button variant="ghost" className="sup-fold" aria-expanded={open} onClick={onClick}>
      <ChevronDownIcon />
      {children}
    </Button>
  );
}

/** The height a message may have before it is cut, in px: eight lines. */
const TALL = 160;

function Said({ sender, at, text }: Pick<SupportMessage, 'sender' | 'at' | 'text'>) {
  const { t } = useTranslation('system');
  const box = useRef<HTMLParagraphElement>(null);
  const [tall, setTall] = useState(false);
  const [open, setOpen] = useState(false);
  // Measured, because how many lines a text takes depends on the width of the screen.
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const o = new ResizeObserver(() => {
      if (el.clientWidth > 0) setTall(el.scrollHeight > TALL);
    });
    o.observe(el);
    return () => o.disconnect();
  }, [text]);
  return (
    <article className={`sup-card is-${sender}`}>
      <header>
        <b>{t(`support.requests.from.${sender}`)}</b>
        <time dateTime={at}>{formatScheduleTime(at)}</time>
      </header>
      <p ref={box} className={tall && !open ? 'sup-said is-cut' : 'sup-said'}>
        {text}
      </p>
      {tall && (
        <Fold open={open} onClick={() => setOpen(!open)}>
          {t(open ? 'support.requests.less' : 'support.requests.more')}
        </Fold>
      )}
    </article>
  );
}
