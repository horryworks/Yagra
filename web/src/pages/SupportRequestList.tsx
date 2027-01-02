// SPDX-License-Identifier: AGPL-3.0-only
// The requests sent to the developers from here, and what was said about each (ADR-300).
//
// Core asks the developers' server only when a row asks core, so a row does that when it appears
// and once a minute while somebody looks at the screen. Rows beyond the first few appear when asked
// for, for the same reason.

import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Card } from '../components/ui/Card';
import { Inline, Stack } from '../components/ui/Page';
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
import { createReadGate, pollWhileVisible } from '../lib/sharedPoll';
import type { SupportConversation, SupportMessage, SupportRequestRow } from '../types/api';
import { gained, isPosted, talkFailure, threadOf, WHAT_MAX, wordOf, type TalkFailure } from './supportFile';

const FIRST = 10;

/** How often a row on screen looks for an answer. The server itself gets one within five minutes. */
const ANSWER_POLL_MS = 60_000;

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
  const [unread, setUnread] = useState<TalkFailure | null>(null);
  const [unsent, setUnsent] = useState<TalkFailure | null>(null);
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);

  // Counts what was sent, so that a question asked before a message cannot take it off the screen.
  const sent = useRef(0);
  const [gate] = useState(createReadGate);

  const ask = useCallback(() => {
    const done = gate.begin();
    const before = sent.current;
    api
      .getSupportConversation(request.id)
      .then((next) => {
        setUnread(null);
        if (sent.current === before) setTalk(next);
      })
      .catch((e: unknown) => setUnread(talkFailure(e)))
      .finally(done);
  }, [request.id, gate]);
  useEffect(ask, [ask]);
  // What the developers no longer keep does not come back.
  const gone = unread === 'gone' || unsent === 'gone';
  useEffect(() => {
    if (gone) return undefined;
    return pollWhileVisible(() => {
      if (!gate.busy()) ask();
    }, ANSWER_POLL_MS);
  }, [ask, gate, gone]);

  const say = () => {
    const words = text.trim();
    const took = (next: SupportConversation) => {
      sent.current += 1;
      setTalk(next);
      setText('');
    };
    setSending(true);
    setUnsent(null);
    api
      .addSupportMessage(request.id, words)
      .then(took)
      .catch(async (e: unknown) => {
        const why = talkFailure(e);
        // Only the answer may have been lost; sent again, the message would be there twice.
        const now =
          why === 'unreachable' || why === 'internal'
            ? await api.getSupportConversation(request.id).catch(() => null)
            : null;
        if (now && gained(talk, now, words)) took(now);
        else setUnsent(why);
      })
      .finally(() => setSending(false));
  };

  // One its sender published is not known to the developers' server.
  const url = request.issue_url ?? talk?.public_url;
  const trouble = unsent ?? unread;
  const word = talk && wordOf(talk);
  const last = talk && (talk.messages.at(-1)?.at ?? request.created_at);
  return (
    <details className="sup-row sup-ticket">
      <summary>
        <ChevronDownIcon />
        <ClippedText className="sup-title" text={request.title} />
        <Inline as="span">
          {talk?.state && (
            <Badge>{t(`support.requests.state.${talk.state}`)}</Badge>
          )}
          {word && (
            <Badge tone={word === 'answered' ? 'info' : 'neutral'}>{t(`support.requests.${word}`)}</Badge>
          )}
          {!talk && unread && <Badge tone="warning">{t('support.requests.unknown')}</Badge>}
        </Inline>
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
        {gone ? null : talk ? (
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
          unread && (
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
